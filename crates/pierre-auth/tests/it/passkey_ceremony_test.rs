// ABOUTME: carnet#1849 — passkey registration and the grant-bound approval assertion, driven by webauthn-rs's software passkey
// ABOUTME: Ceremonies are single-use, expire, stay their starter's; a held passkey never approves; a proof approves only its grant

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(missing_docs)]

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_auth::config::PasskeyConfig;
use pierre_auth::passkeys::{PasskeyError, PasskeyService, PasskeySweep, CEREMONY_LIFETIME};
use pierre_database::backends::factory::Database;
use pierre_database::repositories::UserPasskey;
use pierre_test_support::db::create_test_db;
use pierre_test_support::garmin::create_athlete;
use url::Url;
use uuid::Uuid;
use webauthn_authenticator_rs::softpasskey::SoftPasskey;
use webauthn_authenticator_rs::WebauthnAuthenticator;

/// The local issuer: the server on :8081, the web app on :3000.
const LOCAL_ISSUER: &str = "http://localhost:8081";

/// Where the web app runs locally, on another port than the issuer.
const LOCAL_WEB_APP: &str = "http://localhost:3000";

const DIGEST: &str = "review-digest-of-grant-a";

/// An instant with whole seconds, so it reads back exactly on both engines.
fn now() -> Timestamp {
    Timestamp::now().trunc_subsecs(0)
}

struct Fixture {
    db: Database,
    service: PasskeyService,
    athlete: Uuid,
}

async fn fixture(rp_id: Option<&str>, origins: Option<&str>, issuer: &str) -> Fixture {
    let db = create_test_db().await.unwrap();
    let config = PasskeyConfig::from_values(rp_id, origins, issuer)
        .unwrap()
        .expect("passkeys are on for this issuer");
    let service = PasskeyService::new(&config, db.repositories());
    let (athlete, _) = create_athlete(db.repositories()).await.unwrap();
    Fixture {
        db,
        service,
        athlete,
    }
}

async fn local() -> Fixture {
    fixture(None, None, LOCAL_ISSUER).await
}

/// Register `authenticator` for `user` from `origin`, approving from
/// `approves_after`; answers the stored passkey id.
async fn register(
    f: &Fixture,
    user: Uuid,
    authenticator: &mut SoftPasskey,
    origin: &str,
    approves_after: Timestamp,
    at: Timestamp,
) -> String {
    let challenge = f
        .service
        .start_registration(user, "athlete@example.com", "Athlete", at)
        .await
        .unwrap();
    let response = authenticator
        .do_registration(Url::parse(origin).unwrap(), challenge.options)
        .expect("the soft passkey answers the registration");
    f.service
        .finish_registration(
            user,
            &challenge.ceremony_id,
            &serde_json::to_string(&response).unwrap(),
            "Soft passkey",
            approves_after,
            at,
        )
        .await
        .unwrap()
}

/// Start an approval bound to `binding` and have `authenticator` answer it
/// from `origin`; answers the ceremony id and the browser's response.
async fn assert_with(
    f: &Fixture,
    authenticator: &mut SoftPasskey,
    origin: &str,
    binding: &str,
    at: Timestamp,
) -> (String, String) {
    let challenge = f
        .service
        .start_approval(f.athlete, binding, at)
        .await
        .unwrap();
    let response = authenticator
        .do_authentication(Url::parse(origin).unwrap(), challenge.options)
        .expect("the soft passkey answers the assertion");
    (
        challenge.ceremony_id,
        serde_json::to_string(&response).unwrap(),
    )
}

/// A passkey registered from the web app's port under the local issuer
/// approves a grant, and the approval records its use.
#[tokio::test]
async fn a_registered_passkey_approves_the_grant_it_was_asked_for() {
    let f = local().await;
    let mut authenticator = SoftPasskey::new(true);
    let t = now();

    let id = register(&f, f.athlete, &mut authenticator, LOCAL_WEB_APP, t, t).await;
    let stored =
        f.db.repositories()
            .user_passkeys
            .list_passkeys(f.athlete)
            .await
            .unwrap();
    assert_eq!(stored.len(), 1, "one passkey registered");
    assert_eq!(stored[0].id, id);
    assert_eq!(stored[0].name, "Soft passkey");
    assert_eq!(stored[0].approves_after, t);
    assert_eq!(stored[0].last_used_at, None, "never used yet");

    let used = t + Elapsed::minutes(1);
    let (ceremony, response) =
        assert_with(&f, &mut authenticator, LOCAL_WEB_APP, DIGEST, used).await;
    f.service
        .finish_approval(f.athlete, &ceremony, DIGEST, &response, used)
        .await
        .unwrap();

    let after =
        f.db.repositories()
            .user_passkeys
            .get_passkey(&id, f.athlete)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(after.last_used_at, Some(used), "the approval is recorded");
}

/// Under RP ID `dravr.ai`, a passkey registered on one listed origin
/// approves on another, and an unlisted origin or port is refused. (The
/// local suites register from the web app's port under the server's, which
/// proves a `localhost` issuer allows any port.)
#[tokio::test]
async fn a_parent_rp_id_serves_every_listed_origin_and_no_other() {
    let f = fixture(
        Some("dravr.ai"),
        Some("https://app.dravr.ai,https://mcp.dravr.ai"),
        "https://app.dravr.ai",
    )
    .await;
    let mut authenticator = SoftPasskey::new(true);
    let t = now();

    register(
        &f,
        f.athlete,
        &mut authenticator,
        "https://app.dravr.ai",
        t,
        t,
    )
    .await;
    let (ceremony, response) =
        assert_with(&f, &mut authenticator, "https://mcp.dravr.ai", DIGEST, t).await;
    f.service
        .finish_approval(f.athlete, &ceremony, DIGEST, &response, t)
        .await
        .unwrap();

    // Another host under the RP ID, and a listed host on another port: a
    // deployed issuer matches origins exactly.
    for unlisted in ["https://other.dravr.ai", "https://app.dravr.ai:8443"] {
        let (ceremony, response) = assert_with(&f, &mut authenticator, unlisted, DIGEST, t).await;
        let refused = f
            .service
            .finish_approval(f.athlete, &ceremony, DIGEST, &response, t)
            .await;
        assert!(
            matches!(refused, Err(PasskeyError::Rejected)),
            "{unlisted} is not listed, so it cannot approve: {refused:?}"
        );
    }
}

/// A registration ceremony finishes once; an approval ceremony too, so a
/// replayed assertion approves nothing.
#[tokio::test]
async fn a_ceremony_finishes_once() {
    let f = local().await;
    let mut authenticator = SoftPasskey::new(true);
    let t = now();

    let challenge = f
        .service
        .start_registration(f.athlete, "athlete@example.com", "Athlete", t)
        .await
        .unwrap();
    let response = serde_json::to_string(
        &authenticator
            .do_registration(Url::parse(LOCAL_WEB_APP).unwrap(), challenge.options)
            .unwrap(),
    )
    .unwrap();
    f.service
        .finish_registration(f.athlete, &challenge.ceremony_id, &response, "Key", t, t)
        .await
        .unwrap();
    let again = f
        .service
        .finish_registration(f.athlete, &challenge.ceremony_id, &response, "Key", t, t)
        .await;
    assert!(
        matches!(again, Err(PasskeyError::CeremonyNotFound)),
        "a registration ceremony is spent: {again:?}"
    );

    let (ceremony, response) = assert_with(&f, &mut authenticator, LOCAL_WEB_APP, DIGEST, t).await;
    f.service
        .finish_approval(f.athlete, &ceremony, DIGEST, &response, t)
        .await
        .unwrap();
    let replay = f
        .service
        .finish_approval(f.athlete, &ceremony, DIGEST, &response, t)
        .await;
    assert!(
        matches!(replay, Err(PasskeyError::CeremonyNotFound)),
        "a replayed assertion approves nothing: {replay:?}"
    );
}

/// A ceremony finished after its lifetime is refused, and the sweep then
/// removes it.
#[tokio::test]
async fn an_expired_ceremony_is_refused_and_swept() {
    let f = local().await;
    let mut authenticator = SoftPasskey::new(true);
    let t = now();

    let challenge = f
        .service
        .start_registration(f.athlete, "athlete@example.com", "Athlete", t)
        .await
        .unwrap();
    let response = serde_json::to_string(
        &authenticator
            .do_registration(Url::parse(LOCAL_WEB_APP).unwrap(), challenge.options)
            .unwrap(),
    )
    .unwrap();
    let late = t + CEREMONY_LIFETIME + Elapsed::seconds(1);
    let refused = f
        .service
        .finish_registration(f.athlete, &challenge.ceremony_id, &response, "Key", t, late)
        .await;
    assert!(
        matches!(refused, Err(PasskeyError::CeremonyNotFound)),
        "an expired ceremony cannot be finished: {refused:?}"
    );
    assert!(
        f.db.repositories()
            .user_passkeys
            .list_passkeys(f.athlete)
            .await
            .unwrap()
            .is_empty(),
        "nothing was registered"
    );

    assert_eq!(
        f.service.sweep_expired(late).await.unwrap(),
        PasskeySweep {
            ceremonies: 1,
            enrolment_links: 0
        },
        "the expired ceremony is swept"
    );
}

/// An athlete with no passkey and one whose only passkey is on hold are
/// told apart; the held passkey approves once its hold ends.
#[tokio::test]
async fn a_held_passkey_cannot_approve_until_its_hold_ends() {
    let f = local().await;
    let mut authenticator = SoftPasskey::new(true);
    let t = now();

    let none = f.service.start_approval(f.athlete, DIGEST, t).await;
    assert!(
        matches!(none, Err(PasskeyError::NoPasskey)),
        "no passkey at all: {none:?}"
    );

    let hold_ends = t + Elapsed::hours(24);
    register(
        &f,
        f.athlete,
        &mut authenticator,
        LOCAL_WEB_APP,
        hold_ends,
        t,
    )
    .await;
    let held = f
        .service
        .start_approval(f.athlete, DIGEST, t + Elapsed::hours(23))
        .await;
    match held {
        Err(PasskeyError::OnlyHeldPasskeys { approves_after }) => {
            assert_eq!(approves_after, hold_ends, "the page can say when");
        }
        other => panic!("a held passkey must not be offered: {other:?}"),
    }

    let (ceremony, response) =
        assert_with(&f, &mut authenticator, LOCAL_WEB_APP, DIGEST, hold_ends).await;
    f.service
        .finish_approval(f.athlete, &ceremony, DIGEST, &response, hold_ends)
        .await
        .unwrap();
}

/// A passkey removed between the start and the finish of an approval no
/// longer approves, though its assertion verifies.
#[tokio::test]
async fn a_passkey_removed_mid_ceremony_does_not_approve() {
    let f = local().await;
    let mut authenticator = SoftPasskey::new(true);
    let t = now();

    let id = register(&f, f.athlete, &mut authenticator, LOCAL_WEB_APP, t, t).await;
    let (ceremony, response) = assert_with(&f, &mut authenticator, LOCAL_WEB_APP, DIGEST, t).await;
    assert!(
        f.db.repositories()
            .user_passkeys
            .delete_passkey(&id, f.athlete)
            .await
            .unwrap(),
        "the athlete held the passkey removed"
    );
    let refused = f
        .service
        .finish_approval(f.athlete, &ceremony, DIGEST, &response, t)
        .await;
    assert!(
        matches!(refused, Err(PasskeyError::PasskeyNotEligible)),
        "a removed passkey approves nothing: {refused:?}"
    );
}

/// A passkey put back on hold between the start and the finish of an
/// approval (a recovery replacing it, say) no longer approves.
#[tokio::test]
async fn a_passkey_put_on_hold_mid_ceremony_does_not_approve() {
    let f = local().await;
    let mut authenticator = SoftPasskey::new(true);
    let t = now();
    let repos = f.db.repositories();

    let id = register(&f, f.athlete, &mut authenticator, LOCAL_WEB_APP, t, t).await;
    let (ceremony, response) = assert_with(&f, &mut authenticator, LOCAL_WEB_APP, DIGEST, t).await;
    let stored = repos
        .user_passkeys
        .get_passkey(&id, f.athlete)
        .await
        .unwrap()
        .unwrap();
    assert!(
        repos
            .user_passkeys
            .delete_passkey(&id, f.athlete)
            .await
            .unwrap(),
        "the athlete held the passkey"
    );
    repos
        .user_passkeys
        .insert_passkey(&UserPasskey {
            approves_after: t + Elapsed::hours(24),
            ..stored
        })
        .await
        .unwrap();
    let refused = f
        .service
        .finish_approval(f.athlete, &ceremony, DIGEST, &response, t)
        .await;
    assert!(
        matches!(refused, Err(PasskeyError::PasskeyNotEligible)),
        "a passkey on hold approves nothing: {refused:?}"
    );
}

/// With one passkey past its hold and one still on it, the approval offers
/// only the first.
#[tokio::test]
async fn only_passkeys_past_their_hold_are_offered() {
    let f = local().await;
    let mut ready = SoftPasskey::new(true);
    let mut held = SoftPasskey::new(true);
    let t = now();

    let ready_id = register(&f, f.athlete, &mut ready, LOCAL_WEB_APP, t, t).await;
    let held_id = register(
        &f,
        f.athlete,
        &mut held,
        LOCAL_WEB_APP,
        t + Elapsed::hours(24),
        t,
    )
    .await;
    assert_ne!(ready_id, held_id, "two distinct credentials");

    let challenge = f
        .service
        .start_approval(f.athlete, DIGEST, t)
        .await
        .unwrap();
    let offered: Vec<String> = challenge
        .options
        .public_key
        .allow_credentials
        .iter()
        .map(|c| URL_SAFE_NO_PAD.encode(&c.id))
        .collect();
    assert_eq!(offered, vec![ready_id], "the held passkey is not offered");
}

/// A proof made for one grant does not approve another, and the attempt
/// spends the ceremony.
#[tokio::test]
async fn a_proof_for_one_grant_does_not_approve_another() {
    let f = local().await;
    let mut authenticator = SoftPasskey::new(true);
    let t = now();

    register(&f, f.athlete, &mut authenticator, LOCAL_WEB_APP, t, t).await;
    let (ceremony, response) = assert_with(&f, &mut authenticator, LOCAL_WEB_APP, DIGEST, t).await;
    let other = f
        .service
        .finish_approval(
            f.athlete,
            &ceremony,
            "review-digest-of-grant-b",
            &response,
            t,
        )
        .await;
    assert!(
        matches!(other, Err(PasskeyError::BindingMismatch)),
        "a proof is bound to its grant: {other:?}"
    );
    let retry = f
        .service
        .finish_approval(f.athlete, &ceremony, DIGEST, &response, t)
        .await;
    assert!(
        matches!(retry, Err(PasskeyError::CeremonyNotFound)),
        "the mismatched attempt spent the ceremony: {retry:?}"
    );
}

/// Another athlete cannot finish a ceremony, and trying leaves it for its
/// owner; a registration ceremony cannot finish an approval.
#[tokio::test]
async fn a_ceremony_is_its_starters_alone() {
    let f = local().await;
    let (intruder, _) = create_athlete(f.db.repositories()).await.unwrap();
    let mut authenticator = SoftPasskey::new(true);
    let t = now();

    let challenge = f
        .service
        .start_registration(f.athlete, "athlete@example.com", "Athlete", t)
        .await
        .unwrap();
    let response = serde_json::to_string(
        &authenticator
            .do_registration(Url::parse(LOCAL_WEB_APP).unwrap(), challenge.options)
            .unwrap(),
    )
    .unwrap();
    let stolen = f
        .service
        .finish_registration(intruder, &challenge.ceremony_id, &response, "Key", t, t)
        .await;
    assert!(
        matches!(stolen, Err(PasskeyError::CeremonyNotFound)),
        "another athlete's registration: {stolen:?}"
    );
    assert!(
        f.db.repositories()
            .user_passkeys
            .list_passkeys(intruder)
            .await
            .unwrap()
            .is_empty(),
        "the intruder registered nothing"
    );
    f.service
        .finish_registration(f.athlete, &challenge.ceremony_id, &response, "Key", t, t)
        .await
        .expect("the owner still finishes it");

    let (ceremony, response) = assert_with(&f, &mut authenticator, LOCAL_WEB_APP, DIGEST, t).await;
    let stolen = f
        .service
        .finish_approval(intruder, &ceremony, DIGEST, &response, t)
        .await;
    assert!(
        matches!(stolen, Err(PasskeyError::CeremonyNotFound)),
        "another athlete's approval: {stolen:?}"
    );
    f.service
        .finish_approval(f.athlete, &ceremony, DIGEST, &response, t)
        .await
        .expect("the owner still finishes it");

    let registration = f
        .service
        .start_registration(f.athlete, "athlete@example.com", "Athlete", t)
        .await
        .unwrap();
    let crossed = f
        .service
        .finish_approval(f.athlete, &registration.ceremony_id, DIGEST, "{}", t)
        .await;
    assert!(
        matches!(crossed, Err(PasskeyError::CeremonyNotFound)),
        "a registration ceremony is not an approval: {crossed:?}"
    );
}

/// A blank or overlong name is refused before the ceremony is spent.
#[tokio::test]
async fn a_passkey_name_is_checked_before_the_ceremony_is_spent() {
    let f = local().await;
    let mut authenticator = SoftPasskey::new(true);
    let t = now();

    let challenge = f
        .service
        .start_registration(f.athlete, "athlete@example.com", "Athlete", t)
        .await
        .unwrap();
    let response = serde_json::to_string(
        &authenticator
            .do_registration(Url::parse(LOCAL_WEB_APP).unwrap(), challenge.options)
            .unwrap(),
    )
    .unwrap();
    for name in ["   ", &"k".repeat(65)] {
        let refused = f
            .service
            .finish_registration(f.athlete, &challenge.ceremony_id, &response, name, t, t)
            .await;
        assert!(
            matches!(refused, Err(PasskeyError::InvalidName)),
            "{name:?} is no name: {refused:?}"
        );
    }
    f.service
        .finish_registration(
            f.athlete,
            &challenge.ceremony_id,
            &response,
            "k".repeat(64).as_str(),
            t,
            t,
        )
        .await
        .expect("a 64-character name is kept and the ceremony was not spent");
}
