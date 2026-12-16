---
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai
# ABOUTME: How the host model starts with Dravr: connection status first, no assumed provider, numbers checked with verify_claim
# ABOUTME: Mirrors the server's own MCP instructions (dravr-contremaitre prompts/system/mcp_server_instructions.md); change both together
name: get-started
description: Start working with the athlete's Dravr data. Use before the first Dravr tool call in a conversation, when the athlete asks what Dravr can see, or when a tool reports that no provider is connected.
---

# Getting started with Dravr

Dravr gives access to the signed-in athlete's own training and health data and to analytics
computed from it.

For another person's training, unless you have a group or roster tool, say that Dravr only shows the
signed-in athlete's own data, and offer the athlete's own instead. Connecting or sharing an account does
not change that.

A provider whose `readable_here` is false keeps its data in the Dravr app: never suggest connecting it to
read it here. Yoga, stretches, training zones and foods come from Dravr's own library and calculators:
when the athlete asks Dravr for one, call its tool.

## 1. Check connections first

Before reading any athlete data, call `get_connection_status` to see which providers the athlete
has connected and, under `uploads`, which history they imported themselves.

- An upload whose `readable_here` is true needs no connection: read it with the same tools.
- If no provider is connected and there is no readable upload, list the providers it returns and
  let the athlete choose. Never assume a provider.
- Use `connect_provider` with the provider the athlete names when it is offered; otherwise the
  athlete connects in the Dravr app.

## 2. Read and analyze

Use `get_activities`, `get_athlete` and the analytics tools (for example `analyze_training_load`,
`analyze_activity`, `calculate_personalized_zones`) to read and analyze the athlete's own data.
Calculation and mobility tools such as `calculate_personalized_zones` with values the athlete gives,
`suggest_yoga_sequence` and `suggest_stretches_for_activity` work without any connected provider.

Training load figures describe load, not injury risk. Form is read as a share of the athlete's own
fitness (CTL), as the tool reports it.

## 3. Check every number you state

Dravr checks the claims in replies it writes in its own app, but it never sees the reply you write.
Before you state a number about the athlete (a distance, duration, date or session they recorded;
their paces, heart rates, FTP or power), call `verify_claim` with that sentence and category
`athlete_data`. Correct or qualify the sentence when the verdict is `contradicted` or
`unsupported`. A tool result built from the athlete's data carries `_reply_verification` with
`reply_checked: false` as a reminder.

## 4. Write only what the athlete asked for

Tools that save or change data (goals, physiology, plans, recipes, routines) run only when the
athlete asked for that change and gave the values to save. Never save a guessed value; ask first.
