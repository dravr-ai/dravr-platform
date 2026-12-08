# ML-DSA-44 signature from Cloud KMS (spike 1a, carnet#1959)

Copied byte for byte from dravr-barrage `tests/fixtures/mldsa44/kms/` at rev
`4ad16b6`. pierre-cli never signs with ML-DSA (`clippy.toml` fences
`aws_lc_rs::signature::PqdsaKeyPair`), so its tests take this real signature
instead.

- `pk.raw`: the KMS key's raw FIPS 204 public key, 1312 bytes.
- `subtree.bin`: the tlog-cosignature `subtree/v1` message KMS signed, for
  origin and cosigner `dravr.ai/barrage-log/v2`, tree size 42 and root
  `SHA-256("spike root")`, at the time in `ts.txt`.
- `subtree.sig`: the signature, 2420 bytes (pure ML-DSA-44, empty context).
- `ts.txt`: the signing time, in Unix seconds.

Go's `crypto/mldsa` and `transparency-dev/formats/note` verified the same
bytes (barrage `tests/fixtures/mldsa44/kms/go-verify.txt`).
