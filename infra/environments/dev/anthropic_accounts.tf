# ABOUTME: Takes the anthropic tier's third API key out of terraform without destroying its secret
# ABOUTME: A removed block, so the apply forgets the secret instead of deleting it and its key versions
#
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai
#
# The third key (the secret below, created by hand and adopted by an import
# block) was rejected by Anthropic as an invalid x-api-key at every startup
# probe, so the chain and the service no longer use it (2026-12-01). The
# secret belongs to the account that minted it, so terraform lets go of it
# rather than destroying it: deleting a secret also deletes every version.
# Once an apply has dropped it from the state the block is inert and can be
# deleted; the secret itself is deleted by hand, if ever.
removed {
  from = module.secrets.google_secret_manager_secret.anthropic_api_key_3

  lifecycle {
    destroy = false
  }
}
