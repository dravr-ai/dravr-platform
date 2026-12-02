// ABOUTME: JWKS (JSON Web Key Set) endpoint implementation for asymmetric JWT validation
// ABOUTME: Provides RS256/ES256 key generation, rotation, and public key distribution via JWKS endpoint
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! JWKS (JSON Web Key Set) Management
//!
//! This module provides:
//! - RSA key pair generation for RS256 JWT signing
//! - JWKS JSON format for public key distribution
//! - Automatic key rotation with configurable intervals
//! - Key versioning for rolling key updates
//!
//! ## Security Model
//!
//! - Private keys never leave the server, and are persisted AES-256-GCM
//!   encrypted with their key id bound in as AAD
//! - Public keys distributed via `/.well-known/jwks.json`
//! - Multiple keys supported for graceful rotation
//! - Old keys retained during rotation window
//!
//! ## Example
//!
//! ```rust,no_run
//! use pierre_auth::admin::jwks::JwksManager;
//! use pierre_core::errors::AppResult;
//!
//! # async fn example() -> AppResult<()> {
//! let mut manager = JwksManager::new();
//!
//! // Generate initial RSA key pair
//! manager.generate_rsa_key_pair("key_2025_01")?;
//!
//! // Get JWKS for public distribution
//! let jwks_json = manager.get_jwks_json()?;
//!
//! // Rotate keys (keeps old keys for validation)
//! manager.rotate_keys()?;
//! # Ok(())
//! # }
//! ```

use std::collections::HashMap;
use std::fmt;

use dravr_tronc::date_pattern;
use dravr_tronc::dates::{Pattern, Timestamp};
use getrandom::SysRng;
use jsonwebtoken::{
    decode, decode_header, encode, Algorithm, DecodingKey, EncodingKey, Header, Validation,
};
use rsa::pkcs8::{DecodePrivateKey, EncodePrivateKey, EncodePublicKey, LineEnding};
use rsa::{PrivateKey, PublicKey};
use serde::{Deserialize, Serialize};
use serde_json::to_string_pretty;

use pierre_core::admin::jwt::{JwtSigner, JwtVerifier};
use pierre_core::constants::service_names::{ADMIN_API, PIERRE_MCP_SERVER};
use pierre_core::errors::{AppError, AppResult};
use pierre_database::backends::shared::key_material::{
    key_read_event, RSA_KEYPAIR_LOAD_FAILED, RSA_KEYPAIR_MINTED_OVER_CIPHERTEXT,
};
use pierre_database::backends::SecurityRepository;
use tracing::{error, info};

/// `20261117_100005`: the stamp a rotated key's id carries.
const KEY_ID_STAMP: Pattern<Timestamp> = date_pattern!(Timestamp, "%Y%m%d_%H%M%S");

/// RSA key size in bits for RS256 (2048 bits minimum, 4096 bits recommended)
pub const RSA_KEY_SIZE: usize = 4096;

/// Key id of the first keypair a store ever holds.
///
/// Fixed rather than time-derived so that instances booting together against
/// an empty table all insert under the same primary key: the first insert
/// wins, every other one is a no-op, and every instance then re-reads the one
/// stored row. A time-derived id would let racing instances store distinct
/// keys and each settle on a different active one (carnet#696).
pub const FIRST_KEYPAIR_KID: &str = "key_first";

/// Number of historical keys to retain for validation
const MAX_HISTORICAL_KEYS: usize = 3;

/// JWK (JSON Web Key) representation for JWKS endpoint
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonWebKey {
    /// Key type (always "RSA" for RS256)
    pub kty: String,
    /// Public key use (always "sig" for signature)
    #[serde(rename = "use")]
    pub key_use: String,
    /// Key ID for rotation tracking
    pub kid: String,
    /// Algorithm (RS256)
    pub alg: String,
    /// RSA modulus (base64url encoded)
    pub n: String,
    /// RSA exponent (base64url encoded)
    pub e: String,
}

/// JWKS (JSON Web Key Set) container
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonWebKeySet {
    /// Array of public keys
    pub keys: Vec<JsonWebKey>,
}

/// RSA key pair with metadata
///
/// LIMITATION(registre#1964): `RsaKeyPair` carries no `alg`; RS256 is written at each signing and validation site instead of read from the key.
#[derive(Clone)]
pub struct RsaKeyPair {
    /// Unique key identifier
    pub kid: String,
    /// Private key for signing
    pub private_key: PrivateKey,
    /// Public key for verification
    pub public_key: PublicKey,
    /// Key creation timestamp
    pub created_at: Timestamp,
    /// Whether this is the currently active signing key
    pub is_active: bool,
}

impl fmt::Debug for RsaKeyPair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RsaKeyPair")
            .field("kid", &self.kid)
            .field("private_key", &"[REDACTED]")
            .field("public_key", &self.public_key)
            .field("created_at", &self.created_at)
            .field("is_active", &self.is_active)
            .finish()
    }
}

impl RsaKeyPair {
    /// Generate new RSA key pair with production-grade 4096-bit key size
    ///
    /// # Errors
    /// Returns error if key generation fails
    pub fn generate(kid: &str) -> AppResult<Self> {
        Self::generate_with_key_size(kid, RSA_KEY_SIZE)
    }

    /// Generate RSA key pair with configurable key size
    ///
    /// Use 2048 bits for faster test execution, 4096 bits for production security.
    ///
    /// # Errors
    /// Returns error if key generation fails
    pub fn generate_with_key_size(kid: &str, key_size_bits: usize) -> AppResult<Self> {
        // rsa 0.10 takes a rand_core 0.10 rng, which rand 0.9's do not
        // implement: the operating system's, as rsa's own `Generate` uses.
        let private_key = PrivateKey::new(&mut SysRng, key_size_bits)
            .map_err(|e| AppError::internal(format!("Failed to generate RSA private key: {e}")))?;

        let public_key = private_key.to_public_key();

        Ok(Self {
            kid: kid.to_owned(),
            private_key,
            public_key,
            created_at: Timestamp::now(),
            is_active: true,
        })
    }

    /// Convert public key to JWK format
    ///
    /// # Errors
    /// Returns error if key serialization fails
    pub fn to_jwk(&self) -> AppResult<JsonWebKey> {
        // Extract RSA modulus and exponent
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
        use rsa::traits::PublicKeyParts;

        let n = self.public_key.n();
        let e = self.public_key.e();

        // Big-endian with no leading zero bytes, as RFC 7518 §6.3.1 asks;
        // both are public, so a variable-time trim leaks nothing.
        let n_bytes = n.to_be_bytes_trimmed_vartime();
        let e_bytes = e.to_be_bytes_trimmed_vartime();

        let n_b64 = URL_SAFE_NO_PAD.encode(&n_bytes);
        let e_b64 = URL_SAFE_NO_PAD.encode(&e_bytes);

        Ok(JsonWebKey {
            kty: "RSA".to_owned(),
            key_use: "sig".to_owned(),
            kid: self.kid.clone(),
            alg: "RS256".to_owned(),
            n: n_b64,
            e: e_b64,
        })
    }

    /// Export private key as PEM
    ///
    /// # Errors
    /// Returns error if PEM encoding fails
    pub fn export_private_key_pem(&self) -> AppResult<String> {
        self.private_key
            .to_pkcs8_pem(LineEnding::LF)
            .map(|pem| pem.to_string())
            .map_err(|e| AppError::internal(format!("Failed to export private key as PEM: {e}")))
    }

    /// Export public key as PEM
    ///
    /// # Errors
    /// Returns error if PEM encoding fails
    pub fn export_public_key_pem(&self) -> AppResult<String> {
        self.public_key
            .to_public_key_pem(LineEnding::LF)
            .map_err(|e| AppError::internal(format!("Failed to export public key as PEM: {e}")))
    }

    /// Import private key from PEM
    ///
    /// # Errors
    /// Returns error if PEM parsing fails
    pub fn import_private_key_pem(kid: &str, pem: &str) -> AppResult<Self> {
        let private_key = PrivateKey::from_pkcs8_pem(pem).map_err(|e| {
            AppError::invalid_input(format!("Failed to parse private key PEM: {e}"))
        })?;

        let public_key = private_key.to_public_key();

        Ok(Self {
            kid: kid.to_owned(),
            private_key,
            public_key,
            created_at: Timestamp::now(),
            is_active: false, // Imported keys start inactive
        })
    }

    /// Get encoding key for JWT signing
    ///
    /// # Errors
    /// Returns error if PEM export or encoding key creation fails
    pub fn encoding_key(&self) -> AppResult<EncodingKey> {
        // Export to PEM and create encoding key
        let pem = self.export_private_key_pem()?;
        EncodingKey::from_rsa_pem(pem.as_bytes())
            .map_err(|e| AppError::internal(format!("JWT encoding key creation failed: {e}")))
    }

    /// Get decoding key for JWT verification
    ///
    /// # Errors
    /// Returns error if PEM export or decoding key creation fails
    pub fn decoding_key(&self) -> AppResult<DecodingKey> {
        // Export to PEM and create decoding key
        let pem = self.export_public_key_pem()?;
        DecodingKey::from_rsa_pem(pem.as_bytes())
            .map_err(|e| AppError::internal(format!("JWT decoding key creation failed: {e}")))
    }
}

/// JWKS manager for key lifecycle management
#[derive(Debug)]
pub struct JwksManager {
    /// All keys (active and historical)
    keys: HashMap<String, RsaKeyPair>,
    /// Currently active key ID for signing
    active_key_id: Option<String>,
}

impl JwksManager {
    /// Create new JWKS manager
    #[must_use]
    pub fn new() -> Self {
        Self {
            keys: HashMap::new(),
            active_key_id: None,
        }
    }

    /// Generate and register new RSA key pair with production-grade 4096-bit key size
    ///
    /// # Errors
    /// Returns error if key generation or registration fails
    pub fn generate_rsa_key_pair(&mut self, kid: &str) -> AppResult<()> {
        self.generate_rsa_key_pair_with_size(kid, RSA_KEY_SIZE)
    }

    /// Generate and register RSA key pair with configurable key size for testing
    ///
    /// Use 2048 bits for faster test execution, 4096 bits for production security.
    ///
    /// # Errors
    /// Returns error if key generation or registration fails
    pub fn generate_rsa_key_pair_with_size(
        &mut self,
        kid: &str,
        key_size_bits: usize,
    ) -> AppResult<()> {
        let key_pair = RsaKeyPair::generate_with_key_size(kid, key_size_bits)?;

        // Deactivate previous active key if exists
        if let Some(prev_active_kid) = &self.active_key_id {
            if let Some(prev_key) = self.keys.get_mut(prev_active_kid) {
                prev_key.is_active = false;
            }
        }

        // Set new key as active
        self.active_key_id = Some(kid.to_owned());
        self.keys.insert(kid.to_owned(), key_pair);

        Ok(())
    }

    /// Get active signing key
    ///
    /// # Errors
    /// Returns error if no active key exists
    pub fn get_active_key(&self) -> AppResult<&RsaKeyPair> {
        let kid = self
            .active_key_id
            .as_ref()
            .ok_or_else(|| AppError::internal("No active signing key"))?;

        self.keys
            .get(kid)
            .ok_or_else(|| AppError::internal(format!("Active key not found: {kid}")))
    }

    /// Get key by ID
    #[must_use]
    pub fn get_key(&self, kid: &str) -> Option<&RsaKeyPair> {
        self.keys.get(kid)
    }

    /// Register an existing RSA key pair from PEM format (for database loading)
    ///
    /// # Errors
    /// Returns error if key import or registration fails
    pub fn register_keypair_from_pem(
        &mut self,
        kid: &str,
        private_key_pem: &str,
        created_at: Timestamp,
        is_active: bool,
    ) -> AppResult<()> {
        let mut key_pair = RsaKeyPair::import_private_key_pem(kid, private_key_pem)?;
        key_pair.created_at = created_at;
        key_pair.is_active = is_active;

        // If this key is marked active, deactivate current active key
        if is_active {
            if let Some(prev_active_kid) = &self.active_key_id {
                if let Some(prev_key) = self.keys.get_mut(prev_active_kid) {
                    prev_key.is_active = false;
                }
            }
            self.active_key_id = Some(kid.to_owned());
        }

        self.keys.insert(kid.to_owned(), key_pair);
        Ok(())
    }

    /// Load keys from database tuples
    ///
    /// # Errors
    /// Returns error if key import fails
    pub fn load_keys_from_database(
        &mut self,
        keypairs: Vec<(String, String, String, Timestamp, bool)>,
    ) -> AppResult<()> {
        for (kid, private_key_pem, _public_key_pem, created_at, is_active) in keypairs {
            self.register_keypair_from_pem(&kid, &private_key_pem, created_at, is_active)?;
        }
        Ok(())
    }

    /// Generate JWKS JSON for public key distribution
    ///
    /// # Errors
    /// Returns error if JWK serialization fails
    pub fn get_jwks_json(&self) -> AppResult<String> {
        let jwks = self.get_jwks()?;
        to_string_pretty(&jwks)
            .map_err(|e| AppError::internal(format!("Failed to serialize JWKS: {e}")))
    }

    /// Get JWKS structure
    ///
    /// # Errors
    /// Returns error if JWK conversion fails
    pub fn get_jwks(&self) -> AppResult<JsonWebKeySet> {
        let mut keys = Vec::new();

        for key_pair in self.keys.values() {
            keys.push(key_pair.to_jwk()?);
        }

        Ok(JsonWebKeySet { keys })
    }

    /// Rotate keys - generate new key and mark old key as historical
    ///
    /// # Errors
    /// Returns error if key generation fails
    pub fn rotate_keys(&mut self) -> AppResult<String> {
        self.rotate_keys_with_size(RSA_KEY_SIZE)
    }

    /// Rotate keys with custom key size - generate new key and mark old key as historical
    ///
    /// # Errors
    /// Returns error if key generation fails
    pub fn rotate_keys_with_size(&mut self, key_size_bits: usize) -> AppResult<String> {
        let new_kid = format!("key_{}", Timestamp::now().format_with(&KEY_ID_STAMP));

        self.generate_rsa_key_pair_with_size(&new_kid, key_size_bits)?;

        // Clean up old keys (keep only MAX_HISTORICAL_KEYS)
        self.cleanup_old_keys();

        Ok(new_kid)
    }

    /// Remove old keys beyond retention limit
    fn cleanup_old_keys(&mut self) {
        if self.keys.len() <= MAX_HISTORICAL_KEYS {
            return;
        }

        // Sort keys by creation time, with kid as tiebreaker for deterministic behavior
        // This ensures consistent ordering on systems with low timestamp resolution (Windows)
        let mut sorted_keys: Vec<_> = self
            .keys
            .iter()
            .map(|(kid, key)| (kid.clone(), key.created_at))
            .collect();

        sorted_keys.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));

        // Remove oldest keys beyond limit
        let to_remove = sorted_keys.len() - MAX_HISTORICAL_KEYS;
        for (kid, _) in sorted_keys.iter().take(to_remove) {
            if Some(kid) != self.active_key_id.as_ref() {
                self.keys.remove(kid);
            }
        }
    }

    /// Sign admin token claims using RS256
    ///
    /// # Errors
    /// Returns error if no active key exists or signing fails
    pub fn sign_admin_token<T: Serialize>(&self, claims: &T) -> AppResult<String> {
        let active_key = self.get_active_key()?;

        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some(active_key.kid.clone());

        let encoding_key = active_key.encoding_key()?;

        encode(&header, claims, &encoding_key)
            .map_err(|e| AppError::internal(format!("Failed to encode RS256 admin JWT: {e}")))
    }

    /// Verify admin token and extract claims
    ///
    /// # Errors
    /// Returns error if token verification fails or claims cannot be decoded
    pub fn verify_admin_token<T: for<'de> Deserialize<'de>>(&self, token: &str) -> AppResult<T> {
        // Extract kid from header
        let header = decode_header(token)
            .map_err(|e| AppError::auth_invalid(format!("Failed to decode JWT header: {e}")))?;

        let kid = header
            .kid
            .ok_or_else(|| AppError::auth_invalid("JWT header missing kid"))?;

        // Get corresponding key
        let key_pair = self
            .get_key(&kid)
            .ok_or_else(|| AppError::auth_invalid(format!("Unknown key ID: {kid}")))?;

        let decoding_key = key_pair.decoding_key()?;

        // Set up validation
        let mut validation = Validation::new(Algorithm::RS256);
        validation.set_audience(&[ADMIN_API]);
        validation.set_issuer(&[PIERRE_MCP_SERVER]);

        // Verify and decode
        let token_data = decode::<T>(token, &decoding_key, &validation).map_err(|e| {
            AppError::auth_invalid(format!("Failed to verify RS256 admin JWT: {e}"))
        })?;

        Ok(token_data.claims)
    }
}

/// Generate a keypair under [`FIRST_KEYPAIR_KID`] and store it
/// insert-if-absent; a racing instance's row is left untouched.
///
/// Returns the public PEM of the keypair generated here, so the caller can
/// tell from the row read back whether this instance's insert won.
async fn store_first_keypair(
    security: &dyn SecurityRepository,
    rsa_key_size_bits: usize,
) -> AppResult<String> {
    info!("No persisted RSA keys found, generating the first keypair");
    let mut candidate = JwksManager::new();
    candidate.generate_rsa_key_pair_with_size(FIRST_KEYPAIR_KID, rsa_key_size_bits)?;
    let key = candidate.get_active_key()?;
    let public_key_pem = key.export_public_key_pem()?;
    security
        .save_rsa_keypair(
            FIRST_KEYPAIR_KID,
            &key.export_private_key_pem()?,
            &public_key_pem,
            key.created_at,
            true,
            i32::try_from(rsa_key_size_bits).map_err(|e| {
                AppError::internal(format!("RSA key size exceeds i32 maximum: {e}"))
            })?,
        )
        .await?;
    info!("Stored RSA keypair {FIRST_KEYPAIR_KID} unless a racing instance already had");
    Ok(public_key_pem)
}

/// Count the rows holding ciphertext before the first keypair is minted; a
/// failed count refuses the mint, since the answer decides whether a mint is
/// safe.
async fn count_ciphertext_before_mint(security: &dyn SecurityRepository) -> AppResult<i64> {
    security.count_encrypted_rows().await.inspect_err(|e| {
        if let Some(event) = key_read_event(e, RSA_KEYPAIR_LOAD_FAILED) {
            error!(
                event,
                error_code = ?e.code,
                error = %e,
                "Failed to count encrypted rows before storing the first RSA keypair"
            );
        }
    })
}

/// Say so when the store read back holds a racing instance's first keypair
/// rather than the one generated here.
fn report_first_keypair_stored(stored: &[(String, String, String, Timestamp, bool)], ours: &str) {
    let won = stored
        .iter()
        .any(|(kid, _, public_key_pem, _, _)| kid == FIRST_KEYPAIR_KID && public_key_pem == ours);
    if !won {
        info!("Another instance stored RSA keypair {FIRST_KEYPAIR_KID} first; adopting it");
    }
}

/// Read the keypairs again on a database that holds `encrypted_rows`
/// ciphertext rows while this instance found none.
///
/// A racing instance that stored its keypair after this one looked is
/// adopted; its row is what the count saw. A table still empty means the
/// keypair every live session was signed with is gone (carnet#703): no key
/// is minted, the refusal logs at `ERROR` under
/// [`RSA_KEYPAIR_MINTED_OVER_CIPHERTEXT`] and the instance does not boot.
async fn adopt_racing_keypair_or_refuse(
    security: &dyn SecurityRepository,
    encrypted_rows: i64,
) -> AppResult<Vec<(String, String, String, Timestamp, bool)>> {
    let keypairs = load_rsa_keypairs_or_page(security).await?;
    if keypairs.is_empty() {
        error!(
            event = RSA_KEYPAIR_MINTED_OVER_CIPHERTEXT,
            encrypted_rows,
            "No JWT signing keypair stored on a database that holds ciphertext; refusing to mint one"
        );
        return Err(AppError::config(format!(
            "No RSA signing keypair is stored, but the database holds {encrypted_rows} \
             encrypted rows. Restore the original rsa_keypairs row (the carnet#696 \
             recovery procedure) before booting."
        )));
    }
    info!("Another instance stored RSA keypair {FIRST_KEYPAIR_KID} first; adopting it");
    Ok(keypairs)
}

/// Read every persisted RSA keypair, logging a failure under
/// [`RSA_KEYPAIR_LOAD_FAILED`]: a boot that cannot read its signing keys
/// aborts before the in-process notifier flushes, so the event is its page.
async fn load_rsa_keypairs_or_page(
    security: &dyn SecurityRepository,
) -> AppResult<Vec<(String, String, String, Timestamp, bool)>> {
    security.load_rsa_keypairs().await.inspect_err(|e| {
        if let Some(event) = key_read_event(e, RSA_KEYPAIR_LOAD_FAILED) {
            error!(
                event,
                error_code = ?e.code,
                error = %e,
                "Failed to read the persisted RSA keypairs"
            );
        }
    })
}

/// Load the persisted RSA keypairs, storing the first one when the table is
/// empty, and build the manager that signs with them.
///
/// Only an empty table counts as "no keys": a failed read is returned, so the
/// caller cannot sign with a key the store does not hold. The first keypair is
/// stored under [`FIRST_KEYPAIR_KID`] insert-if-absent and the table is read
/// again, so instances that boot together all load the same single row and
/// sign with the same key (carnet#696). An empty table on a database that
/// holds ciphertext is a lost keypair, never a fresh one: nothing is minted
/// and the boot fails (carnet#703).
///
/// # Errors
/// Returns an error if a database read or write, key generation or key import
/// fails, or if no keypair is stored on a database that holds ciphertext
pub async fn load_or_store_first_keypair(
    security: &dyn SecurityRepository,
    rsa_key_size_bits: usize,
) -> AppResult<JwksManager> {
    let mut keypairs = load_rsa_keypairs_or_page(security).await?;

    if keypairs.is_empty() {
        let encrypted_rows = count_ciphertext_before_mint(security).await?;
        if encrypted_rows > 0 {
            keypairs = adopt_racing_keypair_or_refuse(security, encrypted_rows).await?;
        } else {
            let ours = store_first_keypair(security, rsa_key_size_bits).await?;
            keypairs = load_rsa_keypairs_or_page(security).await?;
            report_first_keypair_stored(&keypairs, &ours);
        }
    }

    info!(
        "Loading {} persisted RSA keypairs from database",
        keypairs.len()
    );
    let mut jwks_manager = JwksManager::new();
    jwks_manager.load_keys_from_database(keypairs)?;
    Ok(jwks_manager)
}

impl Default for JwksManager {
    fn default() -> Self {
        Self::new()
    }
}

impl JwtSigner for JwksManager {
    fn sign_token(&self, claims: &serde_json::Value) -> AppResult<String> {
        self.sign_admin_token(claims)
    }
}

impl JwtVerifier for JwksManager {
    fn verify_token(&self, token: &str) -> AppResult<serde_json::Value> {
        self.verify_admin_token(token)
    }
}
