// ABOUTME: carnet#1849 — passkeys, their ceremonies and enrolment links are each person's alone, and single-use where they must be
// ABOUTME: Runs on whichever backend DATABASE_URL names: another person's rows stay invisible, expired rows refuse

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_database::repositories::{
    NewPasskeyEnrolmentLink, PasskeyCeremony, PasskeyCeremonyKind, PasskeyEnrolmentLink,
    PasskeyLinkPurpose, UserPasskey,
};
use pierre_database::RepositoryRegistry;
use pierre_test_support::db::create_test_db;
use pierre_test_support::garmin::create_athlete;
use secrecy::{ExposeSecret, SecretString};
use uuid::Uuid;

/// An instant with whole seconds, so it reads back exactly on both engines.
fn now() -> Timestamp {
    Timestamp::now().trunc_subsecs(0)
}

fn passkey(
    id: &str,
    user_id: Uuid,
    created_at: Timestamp,
    approves_after: Timestamp,
) -> UserPasskey {
    UserPasskey {
        id: id.to_owned(),
        user_id,
        passkey: format!("{{\"cred\":\"{id}\",\"counter\":0}}"),
        name: format!("key {id}"),
        approves_after,
        created_at,
        last_used_at: None,
    }
}

/// A passkey is read, updated and deleted only by the person who holds it:
/// another person's id lists nothing, gets nothing, updates and deletes
/// nothing, and deleting every one of one person's passkeys leaves the
/// other's.
#[tokio::test]
async fn a_passkey_is_its_holders_alone() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let (owner, _) = create_athlete(repos).await.unwrap();
    let (other, _) = create_athlete(repos).await.unwrap();
    let t = now();

    let first = passkey("cred-a", owner, t, t + Elapsed::hours(24));
    let second = passkey("cred-b", owner, t + Elapsed::seconds(1), t);
    let others = passkey("cred-c", other, t, t);
    for p in [&first, &second, &others] {
        repos.user_passkeys.insert_passkey(p).await.unwrap();
    }

    let listed = repos.user_passkeys.list_passkeys(owner).await.unwrap();
    assert_eq!(
        listed,
        vec![first.clone(), second.clone()],
        "oldest first, the owner's only"
    );
    assert_eq!(
        repos
            .user_passkeys
            .get_passkey("cred-a", owner)
            .await
            .unwrap(),
        Some(first.clone())
    );
    assert_eq!(
        repos
            .user_passkeys
            .get_passkey("cred-c", owner)
            .await
            .unwrap(),
        None,
        "another person's passkey is invisible"
    );

    let used = t + Elapsed::minutes(5);
    assert!(!repos
        .user_passkeys
        .update_passkey_after_use("cred-c", owner, "{}", used)
        .await
        .unwrap());
    assert!(repos
        .user_passkeys
        .update_passkey_after_use("cred-a", owner, "{\"counter\":1}", used)
        .await
        .unwrap());
    let updated = repos
        .user_passkeys
        .get_passkey("cred-a", owner)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(updated.passkey, "{\"counter\":1}");
    assert_eq!(updated.last_used_at, Some(used));
    assert_eq!(
        repos
            .user_passkeys
            .get_passkey("cred-c", other)
            .await
            .unwrap(),
        Some(others.clone()),
        "another person's update left it alone"
    );

    assert!(!repos
        .user_passkeys
        .delete_passkey("cred-c", owner)
        .await
        .unwrap());
    assert!(repos
        .user_passkeys
        .delete_passkey("cred-b", owner)
        .await
        .unwrap());
    assert!(!repos
        .user_passkeys
        .delete_passkey("cred-b", owner)
        .await
        .unwrap());

    assert!(repos
        .user_passkeys
        .delete_passkey("cred-a", owner)
        .await
        .unwrap());
    let left = repos.user_passkeys.list_passkeys(owner).await.unwrap();
    assert!(
        left.is_empty(),
        "bug: the owner's deleted passkey is still listed: {left:?}"
    );
    assert_eq!(
        repos.user_passkeys.list_passkeys(other).await.unwrap(),
        vec![others],
        "deleting one person's passkeys leaves another's"
    );
}

fn ceremony(id: &str, user_id: Uuid, expires_at: Timestamp) -> PasskeyCeremony {
    PasskeyCeremony {
        id: id.to_owned(),
        user_id,
        kind: PasskeyCeremonyKind::Authenticate,
        state: SecretString::from(format!("{{\"challenge\":\"{id}\"}}")),
        binding: Some("review-digest".to_owned()),
        expires_at,
    }
}

/// Every field of a ceremony, its state read out, to compare two ceremonies.
fn view(
    c: &PasskeyCeremony,
) -> (
    String,
    Uuid,
    PasskeyCeremonyKind,
    String,
    Option<String>,
    Timestamp,
) {
    (
        c.id.clone(),
        c.user_id,
        c.kind,
        c.state.expose_secret().to_owned(),
        c.binding.clone(),
        c.expires_at,
    )
}

/// A ceremony is taken once, by its owner, while unexpired: a second take,
/// another person's take and a take after expiry all find nothing, and the
/// sweep removes the expired row.
#[tokio::test]
async fn a_ceremony_is_taken_once_by_its_owner_before_it_expires() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let (owner, _) = create_athlete(repos).await.unwrap();
    let (other, _) = create_athlete(repos).await.unwrap();
    let t = now();

    let live = ceremony("live", owner, t + Elapsed::minutes(5));
    let expired = ceremony("expired", owner, t - Elapsed::seconds(1));
    let mut registration = ceremony("register", owner, t + Elapsed::minutes(5));
    registration.kind = PasskeyCeremonyKind::Register;
    registration.binding = None;
    for c in [&live, &expired, &registration] {
        repos
            .passkey_ceremonies
            .insert_passkey_ceremony(c)
            .await
            .unwrap();
    }

    assert_eq!(
        repos
            .passkey_ceremonies
            .take_passkey_ceremony("live", other, t)
            .await
            .unwrap()
            .map(|c| view(&c)),
        None,
        "another person cannot take it"
    );
    assert_eq!(
        repos
            .passkey_ceremonies
            .take_passkey_ceremony("live", owner, t)
            .await
            .unwrap()
            .map(|c| view(&c)),
        Some(view(&live)),
        "bug: the owner's live ceremony did not round-trip"
    );
    assert_eq!(
        repos
            .passkey_ceremonies
            .take_passkey_ceremony("live", owner, t)
            .await
            .unwrap()
            .map(|c| view(&c)),
        None,
        "a ceremony is finished at most once"
    );
    assert_eq!(
        repos
            .passkey_ceremonies
            .take_passkey_ceremony("register", owner, t)
            .await
            .unwrap()
            .map(|c| view(&c)),
        Some(view(&registration)),
        "the kind and an absent binding round-trip"
    );
    assert_eq!(
        repos
            .passkey_ceremonies
            .take_passkey_ceremony("expired", owner, t)
            .await
            .unwrap()
            .map(|c| view(&c)),
        None,
        "an expired ceremony is refused"
    );

    assert_eq!(
        repos
            .passkey_ceremonies
            .delete_expired_passkey_ceremonies(t)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        repos
            .passkey_ceremonies
            .delete_expired_passkey_ceremonies(t)
            .await
            .unwrap(),
        0
    );
}

/// The attempt cap every link token shares (`LINK_TOKEN_MAX_ATTEMPTS`).
const MAX_ATTEMPTS: usize = 5;

const VERIFIER_HASH: &str = "sha256-of-the-verifier";

async fn issue(
    repos: &RepositoryRegistry,
    selector: &str,
    user_id: Uuid,
    purpose: PasskeyLinkPurpose,
    expires_at: Timestamp,
) {
    repos
        .passkey_enrolment_links
        .insert_passkey_enrolment_link(&NewPasskeyEnrolmentLink {
            user_id,
            purpose,
            selector,
            verifier_hash: VERIFIER_HASH,
            expires_at,
        })
        .await
        .unwrap();
}

/// A link is redeemed once, before it expires: the redemption names its
/// account and purpose; a second redemption, an expired link and an unknown
/// selector are refused, and the sweep removes expired links.
#[tokio::test]
async fn an_enrolment_link_is_redeemed_once_before_it_expires() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let (owner, _) = create_athlete(repos).await.unwrap();
    let t = now();
    let expires = t + Elapsed::hours(1);

    issue(
        repos,
        "sel-live",
        owner,
        PasskeyLinkPurpose::Recover,
        expires,
    )
    .await;
    issue(
        repos,
        "sel-expired",
        owner,
        PasskeyLinkPurpose::Enrol,
        t - Elapsed::seconds(1),
    )
    .await;
    let links = &repos.passkey_enrolment_links;

    let redeemed = links
        .redeem_passkey_enrolment_link("sel-live", VERIFIER_HASH)
        .await
        .expect("a live link redeems");
    assert_eq!(
        redeemed,
        PasskeyEnrolmentLink {
            user_id: owner,
            purpose: PasskeyLinkPurpose::Recover,
            expires_at: expires,
        }
    );
    assert!(
        links
            .redeem_passkey_enrolment_link("sel-live", VERIFIER_HASH)
            .await
            .is_err(),
        "a link is redeemed at most once"
    );
    assert!(
        links
            .redeem_passkey_enrolment_link("sel-expired", VERIFIER_HASH)
            .await
            .is_err(),
        "an expired link is refused"
    );
    assert!(links
        .redeem_passkey_enrolment_link("sel-unknown", VERIFIER_HASH)
        .await
        .is_err());

    assert_eq!(
        links
            .delete_expired_passkey_enrolment_links(t)
            .await
            .unwrap(),
        1
    );
}

/// A wrong verifier costs one attempt without spending the link: below the
/// cap the right one still redeems it, and once the cap is reached the right
/// verifier is refused too.
#[tokio::test]
async fn a_wrong_verifier_spends_an_attempt_and_the_cap_locks_the_link() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let (owner, _) = create_athlete(repos).await.unwrap();
    let expires = now() + Elapsed::hours(1);
    issue(
        repos,
        "sel-under",
        owner,
        PasskeyLinkPurpose::Enrol,
        expires,
    )
    .await;
    issue(
        repos,
        "sel-capped",
        owner,
        PasskeyLinkPurpose::Enrol,
        expires,
    )
    .await;
    let links = &repos.passkey_enrolment_links;

    for _ in 0..MAX_ATTEMPTS - 1 {
        assert!(links
            .redeem_passkey_enrolment_link("sel-under", "wrong")
            .await
            .is_err());
    }
    assert_eq!(
        links
            .redeem_passkey_enrolment_link("sel-under", VERIFIER_HASH)
            .await
            .expect("under the cap the right verifier still redeems")
            .user_id,
        owner
    );

    for _ in 0..MAX_ATTEMPTS {
        assert!(links
            .redeem_passkey_enrolment_link("sel-capped", "wrong")
            .await
            .is_err());
    }
    assert!(
        links
            .redeem_passkey_enrolment_link("sel-capped", VERIFIER_HASH)
            .await
            .is_err(),
        "at the cap the link is locked, the right verifier included"
    );
}

/// Checking a link reads what it opens without spending it: the right
/// verifier checks any number of times and still redeems once after; a wrong
/// one costs an attempt as a redemption's does, so checks reach the cap too.
#[tokio::test]
async fn checking_a_link_spends_nothing_but_a_wrong_guess() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let (owner, _) = create_athlete(repos).await.unwrap();
    let expires = now() + Elapsed::hours(1);
    issue(
        repos,
        "sel-check",
        owner,
        PasskeyLinkPurpose::Recover,
        expires,
    )
    .await;
    issue(
        repos,
        "sel-guess",
        owner,
        PasskeyLinkPurpose::Enrol,
        expires,
    )
    .await;
    let links = &repos.passkey_enrolment_links;

    for _ in 0..MAX_ATTEMPTS + 2 {
        let checked = links
            .check_passkey_enrolment_link("sel-check", VERIFIER_HASH)
            .await
            .expect("the right verifier checks without spending the link");
        assert_eq!(checked.user_id, owner);
        assert_eq!(checked.purpose, PasskeyLinkPurpose::Recover);
    }
    links
        .redeem_passkey_enrolment_link("sel-check", VERIFIER_HASH)
        .await
        .expect("a checked link still redeems");
    assert!(
        links
            .check_passkey_enrolment_link("sel-check", VERIFIER_HASH)
            .await
            .is_err(),
        "a redeemed link checks as nothing"
    );

    for _ in 0..MAX_ATTEMPTS {
        assert!(links
            .check_passkey_enrolment_link("sel-guess", "wrong")
            .await
            .is_err());
    }
    assert!(
        links
            .check_passkey_enrolment_link("sel-guess", VERIFIER_HASH)
            .await
            .is_err(),
        "wrong guesses through the check lock the link"
    );
    assert!(links
        .redeem_passkey_enrolment_link("sel-guess", VERIFIER_HASH)
        .await
        .is_err());
}

/// The hourly budget counts the links sent for one person since an instant,
/// used or not, and nobody else's.
#[tokio::test]
async fn recent_links_are_counted_per_person() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let (owner, _) = create_athlete(repos).await.unwrap();
    let (other, _) = create_athlete(repos).await.unwrap();
    let before = Timestamp::now() - Elapsed::minutes(1);
    let expires = now() + Elapsed::hours(1);
    issue(repos, "sel-one", owner, PasskeyLinkPurpose::Enrol, expires).await;
    issue(
        repos,
        "sel-two",
        owner,
        PasskeyLinkPurpose::Recover,
        expires,
    )
    .await;
    issue(
        repos,
        "sel-other",
        other,
        PasskeyLinkPurpose::Enrol,
        expires,
    )
    .await;
    let links = &repos.passkey_enrolment_links;
    links
        .redeem_passkey_enrolment_link("sel-one", VERIFIER_HASH)
        .await
        .unwrap();

    assert_eq!(
        links
            .count_recent_passkey_enrolment_links(owner, before)
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        links
            .count_recent_passkey_enrolment_links(owner, Timestamp::now() + Elapsed::minutes(1))
            .await
            .unwrap(),
        0
    );
}

/// A recovery stores the new passkey and removes the person's others in one
/// transaction, and nobody else's.
#[tokio::test]
async fn a_recovery_passkey_replaces_its_holders_others_alone() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let (owner, _) = create_athlete(repos).await.unwrap();
    let (other, _) = create_athlete(repos).await.unwrap();
    let t = now();
    for p in [
        passkey("old-a", owner, t, t),
        passkey("old-b", owner, t, t),
        passkey("theirs", other, t, t),
    ] {
        repos.user_passkeys.insert_passkey(&p).await.unwrap();
    }

    let replacement = passkey("new", owner, t, t + Elapsed::hours(24));
    let revoked = repos
        .user_passkeys
        .insert_passkey_replacing_others(&replacement)
        .await
        .unwrap();
    assert_eq!(revoked, 2);
    assert_eq!(
        repos.user_passkeys.list_passkeys(owner).await.unwrap(),
        vec![replacement]
    );
    assert_eq!(
        repos
            .user_passkeys
            .list_passkeys(other)
            .await
            .unwrap()
            .len(),
        1,
        "another person's passkey stays"
    );

    // A replacement whose insert fails changes nothing.
    let duplicate = passkey("theirs", owner, t, t);
    assert!(repos
        .user_passkeys
        .insert_passkey_replacing_others(&duplicate)
        .await
        .is_err());
    assert_eq!(
        repos
            .user_passkeys
            .list_passkeys(owner)
            .await
            .unwrap()
            .len(),
        1,
        "a failed replacement removed nothing"
    );
}
