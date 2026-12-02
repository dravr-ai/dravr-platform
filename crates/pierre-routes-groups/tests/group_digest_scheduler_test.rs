// ABOUTME: Verifies the weekly digest's pure decisions: the tier flag, the Monday slot on the group's clock and its week,
// ABOUTME: the group's zone, the chat it posts into, and the language that chat reads the digest in.

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use dravr_tronc::dates::civil_clock::clock_date;
use dravr_tronc::dates::{Timestamp, Weekday, Zone};
use pierre_core::models::groups::{
    CoachingGroup, GroupChatConnection, GroupDigestMode, GroupRespondMode,
};
use pierre_core::models::messaging::ChannelType;
use pierre_core::models::{RoutineKind, Schedule, TenantId, Weekdays, GROUP_DIGEST_HOUR};
use pierre_groups::strategies::tier::tier_enables_digest;
use pierre_routes_groups::group_digest::{digest_room, plurality_locale, DigestRoom};
use pierre_routes_groups::group_digest_slot::{digest_clock, group_zone, week_key, week_owed};
use std::sync::LazyLock;

use dravr_tronc::dates::{CivilDate, CivilDateTime};
use uuid::Uuid;

static TORONTO: LazyLock<Zone> = LazyLock::new(|| Zone::from_name("America/Toronto").unwrap());
static PARIS: LazyLock<Zone> = LazyLock::new(|| Zone::from_name("Europe/Paris").unwrap());
static AUCKLAND: LazyLock<Zone> = LazyLock::new(|| Zone::from_name("Pacific/Auckland").unwrap());

fn utc(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> Timestamp {
    CivilDate::from_ymd(y, mo, d)
        .and_then(|date| date.and_hms(h, mi, 0))
        .and_then(CivilDateTime::and_utc)
        .unwrap()
}

/// A group that has existed for years, so every week's slot is owed.
fn long_ago() -> Timestamp {
    utc(2020, 1, 1, 0, 0)
}

/// The ISO week whose digest may go out at `now` to a group whose zone is
/// `zone` and that has existed since `owed_since`, read as the routine engine
/// reads it: the Monday slot on the group's clock that is still open at
/// `now`, when that week is owed.
fn due_week(now: Timestamp, zone: Option<&Zone>, owed_since: Timestamp) -> Option<String> {
    let clock = digest_clock(zone.cloned());
    let mondays = Schedule::try_new(Weekdays::of(&[Weekday::Mon]), clock.hour).unwrap();
    let slot = mondays
        .current_or_next(&clock.zone, now, clock.window)
        .filter(|slot| *slot <= now)?;
    week_owed(slot, owed_since).then(|| week_key(clock_date(slot, &clock.zone)))
}

/// The clock of a zoned group is the routine's own hour and window: one
/// Monday slot at 08:00, open until 20:00.
#[test]
fn a_zoned_groups_clock_is_the_digest_routines_hour_and_window() {
    let clock = digest_clock(Some(TORONTO.clone()));
    assert_eq!(
        (clock.hour, clock.window),
        (GROUP_DIGEST_HOUR, RoutineKind::GroupDigest.window()),
        "bug: the group's clock and the routine's stored hour or window disagree"
    );
}

/// A wall-clock time in `zone`, as the UTC instant a wake would see.
fn local(zone: &Zone, y: i32, mo: u32, d: u32, h: u32, mi: u32) -> Timestamp {
    zone.resolve(
        CivilDate::from_ymd(y, mo, d)
            .unwrap()
            .and_hms(h, mi, 0)
            .unwrap(),
    )
    .single()
    .unwrap()
}

#[test]
fn weekly_digest_eligibility_follows_the_tier_flag() {
    // Professional and Enterprise tiers enable weekly_digest; Starter does not.
    assert!(tier_enables_digest("professional"));
    assert!(tier_enables_digest("pro"));
    assert!(tier_enables_digest("enterprise"));
    assert!(!tier_enables_digest("starter"));
    // Unknown plans fall back to the Starter tier (no digest).
    assert!(!tier_enables_digest("free"));
}

/// Monday 2026-09-28 in Montreal: the slot opens at 08:00 and shuts at 20:00.
#[test]
fn the_slot_opens_at_eight_on_monday_and_shuts_at_twenty() {
    let zone = Some(&*TORONTO);
    assert_eq!(
        due_week(local(&TORONTO, 2026, 9, 28, 7, 59), zone, long_ago()),
        None
    );
    assert_eq!(
        due_week(local(&TORONTO, 2026, 9, 28, 8, 0), zone, long_ago()).as_deref(),
        Some("2026-W40")
    );
    assert_eq!(
        due_week(local(&TORONTO, 2026, 9, 28, 19, 59), zone, long_ago()).as_deref(),
        Some("2026-W40")
    );
    assert_eq!(
        due_week(local(&TORONTO, 2026, 9, 28, 20, 0), zone, long_ago()),
        None
    );
    // The 01:39 send that motivated the slot is refused outright.
    assert_eq!(
        due_week(local(&TORONTO, 2026, 9, 29, 1, 39), zone, long_ago()),
        None
    );
}

/// A Monday missed until 20:00 is not made up later that week: the digest is
/// Monday's only, and the next one is the next Monday's (Phil, 2026-11-28).
#[test]
fn a_missed_monday_is_not_made_up_later_that_week() {
    let zone = Some(&*TORONTO);
    assert_eq!(
        due_week(local(&TORONTO, 2026, 9, 29, 10, 0), zone, long_ago()),
        None,
        "bug: Tuesday 10:00 makes up a missed Monday"
    );
    assert_eq!(
        due_week(local(&TORONTO, 2026, 10, 4, 10, 0), zone, long_ago()),
        None,
        "bug: Sunday makes up the Monday before it"
    );
    assert_eq!(
        due_week(local(&TORONTO, 2026, 10, 5, 8, 0), zone, long_ago()).as_deref(),
        Some("2026-W41"),
        "the next Monday opens the next week"
    );
}

/// The slot follows the zone's clock across a DST change, not a fixed offset.
#[test]
fn the_slot_follows_daylight_saving_time() {
    let zone = Some(&*TORONTO);
    // Autumn: EDT (UTC-4) the Monday before, EST (UTC-5) the Monday after the
    // 2026-11-01 change.
    assert_eq!(
        due_week(utc(2026, 10, 26, 12, 0), zone, long_ago()).as_deref(),
        Some("2026-W44")
    );
    assert_eq!(
        due_week(utc(2026, 11, 2, 12, 59), zone, long_ago()),
        None,
        "07:59 EST"
    );
    assert_eq!(
        due_week(utc(2026, 11, 2, 13, 0), zone, long_ago()).as_deref(),
        Some("2026-W45"),
        "08:00 EST"
    );
    // Spring: EST the Monday before, EDT the Monday after the 2026-03-08 change.
    assert_eq!(
        due_week(utc(2026, 3, 2, 12, 0), zone, long_ago()),
        None,
        "07:00 EST"
    );
    assert_eq!(
        due_week(utc(2026, 3, 9, 11, 59), zone, long_ago()),
        None,
        "07:59 EDT"
    );
    assert_eq!(
        due_week(utc(2026, 3, 9, 12, 0), zone, long_ago()).as_deref(),
        Some("2026-W11"),
        "08:00 EDT"
    );
}

/// One instant is a different hour, and can be a different week, in two
/// groups' zones.
#[test]
fn each_zone_reads_its_own_clock_and_calendar() {
    // Monday 08:00 in Paris is 02:00 in Montreal.
    let paris_morning = local(&PARIS, 2026, 9, 28, 8, 0);
    assert_eq!(
        due_week(paris_morning, Some(&*PARIS), long_ago()).as_deref(),
        Some("2026-W40")
    );
    assert_eq!(due_week(paris_morning, Some(&*TORONTO), long_ago()), None);

    // Monday 08:00 in Auckland is still Sunday afternoon in Montreal: the
    // Auckland group's week has opened, and a Montreal group's Monday is
    // neither still open nor come yet.
    let auckland_monday = local(&AUCKLAND, 2026, 10, 5, 8, 0);
    assert_eq!(auckland_monday, utc(2026, 10, 4, 19, 0));
    assert_eq!(
        due_week(auckland_monday, Some(&*AUCKLAND), long_ago()).as_deref(),
        Some("2026-W41")
    );
    assert_eq!(due_week(auckland_monday, Some(&*TORONTO), long_ago()), None);
}

/// With no zone on file the slot is read on UTC and opens at 12:00, which is
/// 08:00 in Montreal and 14:00 in Paris.
#[test]
fn with_no_zone_the_slot_opens_at_noon_utc() {
    assert_eq!(due_week(utc(2026, 9, 28, 11, 59), None, long_ago()), None);
    assert_eq!(
        due_week(utc(2026, 9, 28, 12, 0), None, long_ago()).as_deref(),
        Some("2026-W40")
    );
    assert_eq!(
        due_week(utc(2026, 9, 28, 19, 59), None, long_ago()).as_deref(),
        Some("2026-W40")
    );
    assert_eq!(due_week(utc(2026, 9, 28, 20, 0), None, long_ago()), None);
    // A Tuesday morning before noon UTC is still outside the no-zone window.
    assert_eq!(due_week(utc(2026, 9, 29, 9, 0), None, long_ago()), None);
}

#[test]
fn the_group_zone_is_the_owners_then_the_coachs_then_the_members() {
    let members = [
        Some("Europe/Paris"),
        Some("Europe/Paris"),
        Some("America/Toronto"),
    ];
    assert_eq!(
        group_zone(Some("America/Toronto"), Some("Europe/Paris"), members),
        Some(TORONTO.clone()),
        "the owner's zone wins"
    );
    assert_eq!(
        group_zone(Some("Mars/Olympus"), Some("Europe/Paris"), members),
        Some(PARIS.clone()),
        "an owner zone that does not parse is passed over for the coach's"
    );
    assert_eq!(
        group_zone(None, None, members),
        Some(PARIS.clone()),
        "else the zone most members share"
    );
    assert_eq!(
        group_zone(None, None, [Some("America/Toronto"), Some("Europe/Paris")]),
        Some(TORONTO.clone()),
        "the earliest-joined among equals"
    );
    assert_eq!(
        group_zone(None, Some("nowhere"), [None, Some(""), Some("UTC+2")]),
        None,
        "no usable zone anywhere: the no-zone rule"
    );
}

#[test]
fn the_room_reads_the_language_most_members_read() {
    assert_eq!(plurality_locale(["en", "fr", "en"], "fr"), "en");
    assert_eq!(
        plurality_locale(["en", "fr"], "fr"),
        "fr",
        "a tie goes to the owner"
    );
    assert_eq!(
        plurality_locale(["es", "en", "de"], "de"),
        "de",
        "a three-way tie goes to the owner too"
    );
    assert_eq!(
        plurality_locale(["en", "es", "es", "en", "pt"], "pt"),
        "en",
        "a tie the owner is not in goes to the first voted"
    );
    assert_eq!(plurality_locale([], "fr"), "fr");
}

/// A group whose digest goes to its chat, bound as given.
fn group(channel_type: Option<&str>, chat_id: Option<&str>) -> CoachingGroup {
    group_in_mode(GroupDigestMode::Chat, channel_type, chat_id)
}

fn group_in_mode(
    digest_mode: GroupDigestMode,
    channel_type: Option<&str>,
    chat_id: Option<&str>,
) -> CoachingGroup {
    CoachingGroup {
        id: Uuid::new_v4(),
        tenant_id: Uuid::new_v4().to_string(),
        name: "Les Rouleurs".to_owned(),
        description: None,
        agent_id: "agent".to_owned(),
        owner_id: Uuid::new_v4(),
        coach_user_id: None,
        peer_data_sharing: true,
        respond_mode: GroupRespondMode::default(),
        digest_mode,
        max_members: 20,
        is_active: true,
        channel_type: channel_type.map(str::to_owned),
        channel_chat_id: chat_id.map(str::to_owned),
        chat_connection: None,
        created_at: Timestamp::now(),
        updated_at: Timestamp::now(),
    }
}

#[test]
fn only_a_chat_that_takes_a_proactive_message_is_posted_into() {
    let telegram = group(Some("telegram"), Some("-5284201188"));
    assert_eq!(
        digest_room(&telegram),
        Some(DigestRoom {
            channel: ChannelType::Telegram,
            chat_id: "-5284201188",
            tenant_id: TenantId::parse_str(&telegram.tenant_id).expect("test tenant is a uuid"),
        })
    );
    let slack = group(Some("slack"), Some("C0123"));
    assert_eq!(
        digest_room(&slack).map(|r| r.channel),
        Some(ChannelType::Slack)
    );
    let discord = group(Some("discord"), Some("998877"));
    assert_eq!(
        digest_room(&discord).map(|r| r.channel),
        Some(ChannelType::Discord)
    );

    // Meta refuses a text the platform starts outside its 24-hour window.
    assert_eq!(digest_room(&group(Some("whatsapp"), Some("1203"))), None);
    assert_eq!(digest_room(&group(Some("messenger"), Some("1203"))), None);
    // A REST-created group, and a binding with no chat.
    assert_eq!(digest_room(&group(None, None)), None);
    assert_eq!(digest_room(&group(Some("telegram"), Some("  "))), None);
    assert_eq!(digest_room(&group(Some("carrier-pigeon"), Some("1"))), None);
}

/// A group connected to its chat from the web app lives under its creator's
/// tenant while another tenant's bot serves the chat (carnet#1683): its
/// digest goes through that bot, never through the group's own tenant, which
/// has no channel configuration for the chat.
#[test]
fn a_connected_chat_is_posted_into_through_the_bot_that_serves_it() {
    let bot_tenant = TenantId::generate();
    let mut connected = group(Some("telegram"), Some("-1009001"));
    connected.chat_connection = Some(GroupChatConnection {
        channel_tenant_id: bot_tenant,
        chat_title: Some("Les Rouleurs".to_owned()),
        connected_at: Timestamp::now(),
    });
    assert_eq!(
        digest_room(&connected).map(|room| room.tenant_id),
        Some(bot_tenant),
        "the post goes through the tenant whose bot serves the chat"
    );
}

/// Only a group whose digest goes to its chat is posted into: a Telegram
/// group that turned its digest off, or kept it for its managers, has no
/// room to post to however good its binding.
#[test]
fn only_the_chat_mode_posts_into_the_chat() {
    let bound = |mode| group_in_mode(mode, Some("telegram"), Some("-5284201188"));
    assert_eq!(
        digest_room(&bound(GroupDigestMode::Chat)).map(|r| r.chat_id),
        Some("-5284201188")
    );
    assert_eq!(digest_room(&bound(GroupDigestMode::Off)), None);
    assert_eq!(digest_room(&bound(GroupDigestMode::Managers)), None);
}

/// A group that never chose a mode, and a stored value the enum does not
/// know, both read as off: the digest is opt-in.
#[test]
fn the_digest_mode_defaults_to_off_and_parses_its_three_values() {
    assert_eq!(GroupDigestMode::default(), GroupDigestMode::Off);
    for mode in [
        GroupDigestMode::Off,
        GroupDigestMode::Chat,
        GroupDigestMode::Managers,
    ] {
        assert_eq!(GroupDigestMode::from_str_opt(mode.as_str()), Some(mode));
    }
    assert_eq!(GroupDigestMode::from_str_opt("weekly"), None);
    let legacy: CoachingGroup = serde_json::from_value(serde_json::json!({
        "id": Uuid::new_v4(),
        "tenant_id": "t",
        "name": "Before the mode",
        "description": null,
        "agent_id": "a",
        "owner_id": Uuid::new_v4(),
        "coach_user_id": null,
        "peer_data_sharing": true,
        "max_members": 20,
        "is_active": true,
        "channel_type": "telegram",
        "channel_chat_id": "-1",
        "created_at": Timestamp::now(),
        "updated_at": Timestamp::now(),
    }))
    .unwrap();
    assert_eq!(legacy.digest_mode, GroupDigestMode::Off);
    assert_eq!(digest_room(&legacy), None);
}

/// A group bound on Thursday owes nothing for the week it joined: its first
/// digest is the next Monday's, not a "weekly" recap minutes after the bot
/// arrived. A group created before Monday's slot owes that week, on that
/// Monday.
#[test]
fn a_week_is_owed_only_when_its_monday_slot_came_after_the_group() {
    let zone = Some(&*TORONTO);
    let thursday_bind = local(&TORONTO, 2026, 10, 1, 10, 0);
    assert_eq!(
        due_week(local(&TORONTO, 2026, 10, 1, 10, 15), zone, thursday_bind),
        None,
        "the week the group joined"
    );
    assert_eq!(
        due_week(local(&TORONTO, 2026, 10, 5, 8, 0), zone, thursday_bind).as_deref(),
        Some("2026-W41"),
        "the next Monday"
    );

    let sunday_bind = local(&TORONTO, 2026, 9, 27, 18, 0);
    assert_eq!(
        due_week(local(&TORONTO, 2026, 9, 28, 11, 0), zone, sunday_bind).as_deref(),
        Some("2026-W40"),
        "created before Monday's slot: that Monday is owed"
    );

    let monday_after_slot = local(&TORONTO, 2026, 9, 28, 9, 30);
    assert_eq!(
        due_week(local(&TORONTO, 2026, 9, 28, 9, 45), zone, monday_after_slot),
        None,
        "created on Monday after 08:00"
    );
    assert_eq!(
        due_week(utc(2026, 9, 28, 13, 0), None, utc(2026, 9, 28, 12, 30)),
        None,
        "the no-zone slot is Monday 12:00 UTC"
    );
}
