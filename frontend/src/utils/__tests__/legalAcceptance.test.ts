// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Tests who the app shell shows the accept screen to, and what a ticked box sends (carnet#1081)
// ABOUTME: Outstanding shows it for every status but suspended; absent, settled or an impersonation never does

import { describe, it, expect } from 'vitest'
import type { LegalStatus, User } from '@pierre/shared-types'
import {
  isLegalAcceptanceRefusal,
  legalAcceptanceOf,
  legalGateStatus,
  legalNoticeStatus,
  legalStatusFromRefusal,
} from '../legalAcceptance'
import {
  ACCEPTED_CURRENT,
  ACCEPTED_OLDER,
  IN_NOTICE,
  LEGAL_ACCEPTANCE_EN,
  LEGAL_REQUIREMENT,
  NEVER_ACCEPTED,
} from '../../test/legalFixtures'

function account(patch: Partial<User>): User {
  return {
    id: 'u-1',
    email: 'athlete@example.com',
    is_admin: false,
    role: 'user',
    user_status: 'active',
    tier: 'starter',
    created_at: '2026-12-01T10:00:00+00:00',
    ...patch,
  }
}

describe('legalGateStatus', () => {
  it('shows the screen to an account that owes an acceptance', () => {
    expect(legalGateStatus(account({ legal: NEVER_ACCEPTED }), false)).toBe(NEVER_ACCEPTED)
    expect(legalGateStatus(account({ legal: ACCEPTED_OLDER }), false)).toBe(ACCEPTED_OLDER)
  })

  it('shows it to Pending and admin accounts too', () => {
    expect(legalGateStatus(account({ legal: NEVER_ACCEPTED, user_status: 'pending' }), false)).toBe(NEVER_ACCEPTED)
    expect(legalGateStatus(account({ legal: NEVER_ACCEPTED, role: 'admin', is_admin: true }), false)).toBe(
      NEVER_ACCEPTED,
    )
  })

  it('stays away once the current versions are accepted', () => {
    expect(legalGateStatus(account({ legal: ACCEPTED_CURRENT }), false)).toBeNull()
  })

  it('stays away when the server did not resolve the status', () => {
    expect(legalGateStatus(account({}), false)).toBeNull()
    expect(legalGateStatus(null, false)).toBeNull()
  })

  it('stays away from a suspended account and an impersonation, which the endpoint refuses', () => {
    expect(legalGateStatus(account({ legal: NEVER_ACCEPTED, user_status: 'suspended' }), false)).toBeNull()
    expect(legalGateStatus(account({ legal: NEVER_ACCEPTED }), true)).toBeNull()
  })
})

describe('the notice period: asked, not refused', () => {
  it('shows the notice, not the screen, while the earlier acceptance is in force', () => {
    expect(legalGateStatus(account({ legal: IN_NOTICE }), false)).toBeNull()
    expect(legalNoticeStatus(account({ legal: IN_NOTICE }), false)).toBe(IN_NOTICE)
  })

  it('shows the screen, not the notice, once owing is refused', () => {
    expect(legalNoticeStatus(account({ legal: ACCEPTED_OLDER }), false)).toBeNull()
    expect(legalNoticeStatus(account({ legal: NEVER_ACCEPTED }), false)).toBeNull()
  })

  it('reads a status with no blocking, from a server before the notice period, as refused', () => {
    const older: LegalStatus = { ...ACCEPTED_OLDER }
    delete older.blocking
    expect(legalGateStatus(account({ legal: older }), false)).toBe(older)
    expect(legalNoticeStatus(account({ legal: older }), false)).toBeNull()
  })

  it('shows neither once accepted, nor to a suspended account or an impersonation', () => {
    expect(legalNoticeStatus(account({ legal: ACCEPTED_CURRENT }), false)).toBeNull()
    expect(legalNoticeStatus(account({ legal: IN_NOTICE, user_status: 'suspended' }), false)).toBeNull()
    expect(legalNoticeStatus(account({ legal: IN_NOTICE }), true)).toBeNull()
  })
})

describe('legalStatusFromRefusal', () => {
  it('owes and refuses the refusal requirement, keeping the last acceptance', () => {
    expect(legalStatusFromRefusal(LEGAL_REQUIREMENT, ACCEPTED_OLDER)).toEqual({
      required: LEGAL_REQUIREMENT,
      accepted: ACCEPTED_OLDER.accepted,
      outstanding: true,
      blocking: true,
    })
    expect(legalStatusFromRefusal(LEGAL_REQUIREMENT, undefined).accepted).toBeNull()
  })
})

describe('legalAcceptanceOf', () => {
  it('sends the versions the server named, the age confirmed and the language read in', () => {
    expect(legalAcceptanceOf(LEGAL_REQUIREMENT, 'en')).toEqual(LEGAL_ACCEPTANCE_EN)
  })
})

describe('isLegalAcceptanceRefusal', () => {
  it('matches only the refusal an acceptance answers', () => {
    expect(isLegalAcceptanceRefusal({ response: { data: { details: { action: 'accept_legal_terms' } } } })).toBe(true)
    expect(isLegalAcceptanceRefusal({ response: { data: { details: { action: 'other' } } } })).toBe(false)
    expect(isLegalAcceptanceRefusal({ response: { status: 500 } })).toBe(false)
    expect(isLegalAcceptanceRefusal(null)).toBe(false)
  })
})
