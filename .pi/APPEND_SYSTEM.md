# Dravr platform — environment

Appended to pi's default system prompt. These are the constant notices this repo's Claude
Code `SessionStart` hooks echoed; the dynamic checks live in `.pi/extensions/dravr-session.ts`.

## Ports

`8081` = Pierre Server (RESERVED — never start anything else on it).

## Dev environment

Start the server with `./bin/start-server.sh` and the web app with `./bin/start-frontend.sh`.
Neither starts the fixture API on 9555, which serves the seeded Strava activities and stands in
for Garmin sign-in and pushes; only the setup script does.

`./bin/setup-db-with-seeds-and-oauth-and-start-servers.sh` DELETES the dev database and stops
running services before it seeds. Use it for a fresh checkout or when the seeded users are
missing, never over a healthy stack.

Admin login: `$ADMIN_EMAIL` from `.envrc`. Seeded users: `webtest@pierre.dev` / `WebTest123!`,
`mobiletest@pierre.dev` / `MobileTest1234`, `alice@acme.com` / `DemoUser123!`. The admin token is written to `logs/admin-token.txt`.

## Design system

Use `/skill:design-review` for UI validation before considering frontend work done.
