# ABOUTME: Alerts on the LLM chain's health: a tier's quota or rate limit, a failed startup probe, and fallthroughs
# ABOUTME: Log-based metrics on the API service routed to the same Slack channel as the error alert (carnet#479)
#
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai
#
# On 2026-09-21 the API came up with a chat primary whose account had spent
# its monthly Copilot quota. The startup probe logged a WARNING at 07:49 and
# nothing alerted; the first thing anyone saw was an athlete's turn failing
# at 07:58. Three alerts close that gap, each one a log-based metric on the
# API service's structured LLM lines (every runner line carries
# jsonPayload.provider), routed to the Slack channel monitoring.tf already
# wires:
#
#   1. A tier's quota or rate limit — the account, not the athlete: the
#      athlete's own budget is refused by the ingress before dispatch and
#      never comes back from a runner.
#   2. The LLM startup probe failed — the revision is serving with a primary
#      that cannot answer; the chain, if any, is doing all the work.
#   3. The chain fell through — the primary is being bypassed; a burst of
#      these is the early signal of the next quota incident.

# -----------------------------------------------------------------------------
# 1. A tier's quota or rate limit
# -----------------------------------------------------------------------------

# A metric's label block is immutable in Cloud Monitoring and a metric an
# alert policy references cannot be deleted, so a change to what the label
# means is a new metric the policy is moved to, never an edit in place. What
# a label means is its descriptor (key and description); an extractor that
# read something else than the descriptor declared is a bug, fixed in place:
# the label block is untouched, so terraform updates the metric instead of
# replacing it (dravr-llm-chain-fallthrough, below).
resource "google_logging_metric" "llm_tier_quota" {
  project = var.project_id
  name    = "dravr-llm-tier-quota"

  description = "Counts LLM runner lines on the API service whose error is a provider quota or rate limit (RateLimit, quota_exceeded, 429), one per event, labelled by the tier named in the error."

  # One event, one line: inside a chain the same failure is logged three
  # times — by the runner ("copilot-sdk: turn failed"), by embacle's chain
  # ("fallback: provider failed, trying next", or "fallback: last provider
  # failed, chain exhausted" on the final tier) and by the platform's
  # observer ("LLM tier failed with a provider fault; falling back"). The
  # chain's line is the one counted: every runner type and every tier gets
  # one, the last tier included, and it carries the error text embacle
  # writes ("RateLimit: copilot-sdk: You have exceeded ..."), which is where
  # the tier label comes from — never from the span, whose provider is the
  # primary's name on every tier's line.
  #
  # The tool loops call the chain's HEAD outside embacle's chain (an
  # Anthropic or Copilot head serving a tool turn), so a head refusal there
  # writes no chain line. The platform writes the one line instead
  # ("fallback: tool loop head failed, re-running the turn on the chain's
  # tail", crates/pierre-tool-runtime/src/tool_loop_telemetry.rs), whose
  # error is the platform's text for the same refusal ("LLM provider rate
  # limited or out of quota: anthropic#2: credit balance exhausted: ...").
  # The extractor reads the tier from either shape, so a spent Anthropic
  # credit (HTTP 402, a RateLimit since embacle 0.35) is labelled with the
  # credential that refused: anthropic, anthropic#2, ...
  filter = <<-EOT
    resource.type="cloud_run_revision"
    resource.labels.service_name="${var.service_name}-api"
    jsonPayload.message=~"^fallback: "
    jsonPayload.error=~"(?i)quota|rate.?limit"
  EOT

  metric_descriptor {
    metric_kind = "DELTA"
    value_type  = "INT64"
    unit        = "1"

    labels {
      key         = "tier"
      value_type  = "STRING"
      description = "The LLM tier whose account answered with a quota or rate limit, as named in the error text"
    }
  }

  label_extractors = {
    "tier" = "REGEXP_EXTRACT(jsonPayload.error, \"(?:^RateLimit|out of quota): ([^:]+):\")"
  }
}

# The chain's head tier is left out of this alert (JF, 2026-11-23). The head
# is an Anthropic organization whose credit is spent on purpose, with no
# auto-reload: every time its 15-minute quota cooldown runs out under traffic
# it refuses one call and the turn falls through, which opened this incident
# four times an hour and buried a real refusal on any other tier. A head that
# stops answering altogether is still caught: dravr-llm-startup-probe-failed
# when no tier answers, dravr-llm-chain-fallthrough on a burst of skips.
#
# The head's name is read from var.llm_chain, the one place the chain is
# written, so a reordered chain moves the exclusion with it. Rotating which
# credential the head holds (bin/rotate-llm-head.sh) does not change the name.
locals {
  llm_chain_head = regex("^([^=#,]+)", var.llm_chain)[0]

  # Each policy's text names its window in minutes; the number is the
  # alignment period itself, so the sentence cannot drift from the setting.
  llm_chain_tier_rate_limited_minutes    = tonumber(trimsuffix(var.alert_windows["llm_chain.tier_rate_limited.alignment_period"], "s")) / 60
  llm_chain_startup_probe_failed_minutes = tonumber(trimsuffix(var.alert_windows["llm_chain.startup_probe_failed.alignment_period"], "s")) / 60
  llm_chain_fallthrough_minutes          = tonumber(trimsuffix(var.alert_windows["llm_chain.chain_fallthrough.alignment_period"], "s")) / 60
}

resource "google_monitoring_alert_policy" "llm_tier_rate_limited" {
  project      = var.project_id
  display_name = "dravr-llm-tier-rate-limited"
  combiner     = "OR"

  documentation {
    content   = <<-EOT
      An LLM tier answered with a quota or rate limit in the last ${local.llm_chain_tier_rate_limited_minutes} minutes.
      The tier label names it, read from the error text. This is the platform's account for that
      provider, not an athlete's budget. The chain's head (${local.llm_chain_head})
      is not watched here: its credit is spent on purpose and the chain passes
      over it.

      With a runtime chain configured the next tier is serving the turns;
      without one, athletes are failing right now — reorder PIERRE_LLM_CHAIN
      (infra/environments/dev/main.tf, then `terraform.yml` dev/apply) or lift
      the quota on the account. An `anthropic` or `anthropic#N` tier is an
      Anthropic organization whose prepaid credit is spent (HTTP 402) or
      rate-limited: top up that organization's credit.

      Read the lines:

        gcloud logging read 'resource.labels.service_name="${var.service_name}-api" AND jsonPayload.error=~"(?i)quota|rate.?limit"' --project=${var.project_id} --freshness=30m --limit=20

      Background: on 2026-09-21 the Copilot account's monthly quota was spent
      and nothing alerted until an athlete's turn failed (carnet#478, #479).
    EOT
    mime_type = "text/markdown"
  }

  conditions {
    display_name = "LLM tier quota or rate limit in ${local.llm_chain_tier_rate_limited_minutes}min window"

    condition_threshold {
      filter          = "resource.type=\"cloud_run_revision\" AND metric.type=\"logging.googleapis.com/user/${google_logging_metric.llm_tier_quota.name}\" AND metric.label.tier != \"${local.llm_chain_head}\""
      duration        = var.alert_windows["llm_chain.tier_rate_limited.duration"]
      comparison      = "COMPARISON_GT"
      threshold_value = var.alert_thresholds["llm_chain.tier_rate_limited.threshold"]

      aggregations {
        alignment_period     = var.alert_windows["llm_chain.tier_rate_limited.alignment_period"]
        per_series_aligner   = "ALIGN_SUM"
        cross_series_reducer = "REDUCE_SUM"
        group_by_fields      = ["metric.label.tier"]
      }

      trigger {
        count = var.alert_thresholds["llm_chain.tier_rate_limited.trigger_count"]
      }
    }
  }

  notification_channels = [google_monitoring_notification_channel.slack_alerts.id]

  alert_strategy {
    # A spent quota keeps refusing for hours; the incident stays open while
    # the lines keep coming and closes a while after they stop.
    auto_close = var.alert_windows["llm_chain.tier_rate_limited.auto_close"]
  }
}

# -----------------------------------------------------------------------------
# 2. The LLM startup probe failed
# -----------------------------------------------------------------------------

resource "google_logging_metric" "llm_startup_probe_failed" {
  project = var.project_id
  name    = "dravr-llm-startup-probe-failed"

  description = "Counts 'LLM startup probe failed' lines on the API service: an instance started and no tier of the chain answered its probe, so every chat turn is refused until one does."

  filter = <<-EOT
    resource.type="cloud_run_revision"
    resource.labels.service_name="${var.service_name}-api"
    jsonPayload.message:"LLM startup probe failed"
  EOT

  metric_descriptor {
    metric_kind = "DELTA"
    value_type  = "INT64"
    unit        = "1"

    labels {
      key        = "provider"
      value_type = "STRING"
      # A label's description cannot change in place: rewording it destroys
      # and recreates the metric. It names the chain's head; the line is
      # about the whole chain, as the alert's documentation says.
      description = "The primary provider whose startup probe failed"
    }
  }

  label_extractors = {
    "provider" = "EXTRACT(jsonPayload.provider)"
  }
}

resource "google_monitoring_alert_policy" "llm_startup_probe_failed" {
  project      = var.project_id
  display_name = "dravr-llm-startup-probe-failed"
  combiner     = "OR"

  documentation {
    content   = <<-EOT
      An API instance started and no tier of the LLM chain answered its
      probe. The probe runs before the listener binds and asks only the tiers
      that answer over HTTP; it reports this only when every tier of the
      chain is such a tier and none answered. A chain with a Copilot or CLI
      tier leaves that tier to the first turn instead, so this alert does not
      fire for it. Chat refuses every turn on that instance until a tier
      answers; the first turn after the failure, and then one turn every 5
      minutes, asks again inside its own request and the instance recovers by
      itself when a tier answers. The provider label is the chain's head, not
      the tier at fault.

        gcloud logging read 'resource.labels.service_name="${var.service_name}-api" AND jsonPayload.message:"LLM chain tier"' --project=${var.project_id} --freshness=30m --limit=30

      Those lines give one verdict per tier, each with its cause (a spent
      quota, a rejected token, an unreachable runtime). A single failing tier
      does not fire this alert: the chain passes over it.
    EOT
    mime_type = "text/markdown"
  }

  conditions {
    display_name = "LLM startup probe failed in ${local.llm_chain_startup_probe_failed_minutes}min window"

    condition_threshold {
      filter          = "resource.type=\"cloud_run_revision\" AND metric.type=\"logging.googleapis.com/user/${google_logging_metric.llm_startup_probe_failed.name}\""
      duration        = var.alert_windows["llm_chain.startup_probe_failed.duration"]
      comparison      = "COMPARISON_GT"
      threshold_value = var.alert_thresholds["llm_chain.startup_probe_failed.threshold"]

      aggregations {
        alignment_period     = var.alert_windows["llm_chain.startup_probe_failed.alignment_period"]
        per_series_aligner   = "ALIGN_SUM"
        cross_series_reducer = "REDUCE_SUM"
        group_by_fields      = ["metric.label.provider"]
      }

      trigger {
        count = var.alert_thresholds["llm_chain.startup_probe_failed.trigger_count"]
      }
    }
  }

  notification_channels = [google_monitoring_notification_channel.slack_alerts.id]

  alert_strategy {
    auto_close = var.alert_windows["llm_chain.startup_probe_failed.auto_close"]
  }
}

# -----------------------------------------------------------------------------
# 3. The chain fell through
# -----------------------------------------------------------------------------

resource "google_logging_metric" "llm_chain_fallthrough" {
  project = var.project_id
  name    = "dravr-llm-chain-fallthrough"

  description = "Counts 'Runtime LLM fallback engaged' lines on the API service: a tier failed and the next one took the turn. Labelled by the tier that was bypassed."

  # The label is read from from_provider, the tier the line says was
  # bypassed — every 'Runtime LLM fallback engaged' line carries it, the
  # chain observer's and the tool loops' alike. Never from the span's
  # provider: that is the chain's head on every line, so a bypassed second
  # tier (claude-code#2, anthropic#2) would be labelled as the head. The
  # label's descriptor says "the tier that failed and was bypassed", which is
  # what this extractor reads, so the label block keeps its original meaning
  # (see the header on in-place extractor fixes).

  filter = <<-EOT
    resource.type="cloud_run_revision"
    resource.labels.service_name="${var.service_name}-api"
    jsonPayload.message:"Runtime LLM fallback engaged"
  EOT

  metric_descriptor {
    metric_kind = "DELTA"
    value_type  = "INT64"
    unit        = "1"

    labels {
      key         = "provider"
      value_type  = "STRING"
      description = "The tier that failed and was bypassed"
    }
  }

  label_extractors = {
    "provider" = "EXTRACT(jsonPayload.from_provider)"
  }
}

resource "google_monitoring_alert_policy" "llm_chain_fallthrough" {
  project      = var.project_id
  display_name = "dravr-llm-chain-fallthrough"
  combiner     = "OR"

  documentation {
    content   = <<-EOT
      The runtime chain bypassed a tier (provider label) more than three
      times in ${local.llm_chain_fallthrough_minutes} minutes. Turns are still being served by the tier behind
      it, so this is the early warning, not the outage: read the bypassed
      tier's errors and act before the next tier runs out too.

        gcloud logging read 'resource.labels.service_name="${var.service_name}-api" AND jsonPayload.message:"fallback"' --project=${var.project_id} --freshness=30m --limit=30
    EOT
    mime_type = "text/markdown"
  }

  conditions {
    display_name = "More than ${var.alert_thresholds["llm_chain.chain_fallthrough.threshold"]} chain fallthroughs in ${local.llm_chain_fallthrough_minutes}min window"

    condition_threshold {
      filter          = "resource.type=\"cloud_run_revision\" AND metric.type=\"logging.googleapis.com/user/${google_logging_metric.llm_chain_fallthrough.name}\""
      duration        = var.alert_windows["llm_chain.chain_fallthrough.duration"]
      comparison      = "COMPARISON_GT"
      threshold_value = var.alert_thresholds["llm_chain.chain_fallthrough.threshold"]

      aggregations {
        alignment_period     = var.alert_windows["llm_chain.chain_fallthrough.alignment_period"]
        per_series_aligner   = "ALIGN_SUM"
        cross_series_reducer = "REDUCE_SUM"
        group_by_fields      = ["metric.label.provider"]
      }

      trigger {
        count = var.alert_thresholds["llm_chain.chain_fallthrough.trigger_count"]
      }
    }
  }

  notification_channels = [google_monitoring_notification_channel.slack_alerts.id]

  alert_strategy {
    auto_close = var.alert_windows["llm_chain.chain_fallthrough.auto_close"]
  }
}
