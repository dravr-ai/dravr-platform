-- ABOUTME: Lets a terms receipt name 'messaging_page', the hosted accept page a chat card links to
-- ABOUTME: Widens the source CHECK only; no row changes (carnet#1081)

-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- A messaging-only athlete who owes the Terms gets a card in the chat with a
-- one-hour link to a hosted accept page. A receipt records where it was
-- given, and that page is not the link page's sign-up form ('link_page'):
-- receipts outlive the account and cannot be corrected, so the page has its
-- own source from the first acceptance.
ALTER TABLE legal_acceptance_events
    DROP CONSTRAINT IF EXISTS legal_acceptance_events_source_check;
ALTER TABLE legal_acceptance_events
    ADD CONSTRAINT legal_acceptance_events_source_check
    CHECK (source IN ('signup', 'invitation', 'link_page', 'gate',
                      'hosted_gate', 'seed', 'messaging_page'));
