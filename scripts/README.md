# Scripts Directory

CI/Dev tools for validation, testing, and release of the Dravr MCP Server.

For runtime scripts (starting/stopping services), see [bin/README.md](../bin/README.md).

## Directory Structure

```
scripts/
├── ci/                              # CI pipelines & pre-push validation
│   ├── architectural-validation.sh  # Custom architectural pattern validation
│   ├── validation-patterns.toml     # Pattern definitions for arch validation
│   ├── parse-validation-patterns.py # TOML pattern parser
│   ├── lint-and-test.sh             # Full CI validation suite
│   ├── validate-no-secrets.sh       # Secret/credential detection
│   ├── ensure-mcp-compliance.sh     # MCP protocol compliance
│   ├── security-review.sh           # Authorization & tenant isolation checks
│   ├── check-input-validation.sh    # Division-by-zero, pagination, range checks
│   ├── pre-push-validate.sh         # Marker-based pre-push orchestrator
│   └── pre-push-frontend-tests.sh   # Web frontend pre-push validation
├── testing/                         # Manual/integration test scripts
│   ├── test-postgres.sh             # PostgreSQL integration (requires Docker)
│   ├── run-bridge-tests.sh          # SDK bridge test suite
│   └── clean-test-databases.sh      # Test database cleanup
├── release/                         # Release management
│   ├── prepare-release.sh           # Version bump, validation, commit + tag
│   └── validate-release.sh          # Pre-release consistency checks
├── billing/                         # Stripe account setup
│   ├── stripe-catalogue.sh          # Makes a Stripe account match pierre-core's billing/catalogue.json
│   ├── stripe-catalogue-plan.jq     # The plan: an account's objects + the catalogue -> requests
│   ├── stripe-catalogue.test.sh     # Runs both against a stub stripe CLI
│   ├── signup-to-invoice.sh         # Test-mode billing run, sign-up to invoice, against a published image
│   └── signup-to-invoice/           # Its Resend stand-in and the Checkout payer (Playwright)
├── setup/                           # Dev environment setup
│   ├── setup-claude-code-mcp.sh     # Claude Code session JWT setup
│   ├── check-gh-cli.sh             # GitHub CLI availability check
│   └── add-license-headers.sh       # SPDX license header management
├── auth/                            # Headless first-party sign-in (carnet#787)
│   ├── first-party-sign-in.sh       # Hosted login → auth code → PKCE; prints the token JSON
│   └── first-party-sign-in.js       # Node twin for the SDK tooling and test helpers
├── sdk/                             # SDK tooling
│   └── generate-sdk-types.js        # TypeScript type generation from server schemas
├── profiling/                       # Performance profiling
│   ├── benchmark-compare.sh         # Criterion benchmark comparison
│   ├── flamegraph.sh                # CPU flamegraph generation
│   └── memory-profile.sh            # Memory profiling with DHAT/Valgrind
└── README.md                        # This file
```

## Usage by Category

### Validation (Run Before Commit)
```bash
cargo fmt                                        # Format code
./scripts/ci/architectural-validation.sh         # Architectural patterns
cargo clippy -p <changed-crate>                  # Linting
cargo test --test <test_file> <pattern>          # Targeted tests
```

### Testing Hierarchy

| Level | When | Command |
|-------|------|---------|
| **Targeted** | During development | `cargo test --test <test_file> <pattern>` |
| **Pre-push** | Before git push | `./scripts/ci/pre-push-validate.sh` |
| **Full CI** | Before merge | `./scripts/ci/lint-and-test.sh` |

### Frontend Tests
```bash
./scripts/ci/pre-push-frontend-tests.sh   # ~5-10 seconds
```

### Specialized Testing
```bash
./scripts/testing/test-postgres.sh         # PostgreSQL integration (Docker)
./scripts/testing/run-bridge-tests.sh      # SDK/Bridge tests
./scripts/ci/ensure-mcp-compliance.sh      # MCP protocol compliance
```

### Cleanup
```bash
./scripts/testing/clean-test-databases.sh  # Remove test databases
```

### Stripe Catalogue
```bash
./scripts/billing/stripe-catalogue.sh --account acct_... --dry-run   # Print the differences
./scripts/billing/stripe-catalogue.sh --account acct_... --check     # Exit 1 when the account differs
./scripts/billing/stripe-catalogue.sh --account acct_... --webhook-secret-file PATH   # Write; PATH gets the endpoint's signing secret
```

### Billing run, sign-up to invoice (Stripe test mode)
```bash
./scripts/billing/signup-to-invoice.sh --image <image@sha256:...> --account acct_...   # All eight scenarios
./scripts/billing/signup-to-invoice.sh --image ... --account ... --only 2 --keep       # One scenario; keep the server up
```
The sandbox secret key is read from `~/.config/dravr-stripe/sandbox-secret-key` (`SLICE8_STRIPE_KEY_FILE`); a live key is refused.
Payments run in a visible Google Chrome; scenario 6's cardless trial pays in the real Chrome `SLICE8_TRIAL_CDP` names (`http://127.0.0.1:9222`), where a person may solve Stripe's hCaptcha.

### Release
```bash
./scripts/release/prepare-release.sh 0.3.0           # Full release
./scripts/release/prepare-release.sh 0.3.0 --dry-run  # Preview changes
```

## Script Dependencies

- **ci/architectural-validation.sh** depends on **ci/validation-patterns.toml** and **ci/parse-validation-patterns.py**
- **ci/architectural-validation.sh** calls **ci/security-review.sh** and **ci/check-input-validation.sh** when `--apply-skills` is passed
- **ci/lint-and-test.sh** orchestrates ci/ scripts plus **testing/run-bridge-tests.sh** and **testing/clean-test-databases.sh**
- **ci/pre-push-validate.sh** calls **ci/architectural-validation.sh** and **ci/pre-push-frontend-tests.sh**. It never compiles Rust on a developer machine: see "Where the compile tiers run" in [ci/README.md](ci/README.md)
- **release/prepare-release.sh** calls **release/validate-release.sh**
