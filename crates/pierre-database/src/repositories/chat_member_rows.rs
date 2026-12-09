// ABOUTME: A thread's rows about group members (carnet#1174, carnet#1422): the prompt read that keeps only the readable ones
// ABOUTME: The statements and the reads behind them, emitted per backend inside impl_chat_repository!, like chat_windows

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::fmt;

use dravr_tronc::dates::Timestamp;
use pierre_core::models::RowPlace;
use pierre_core::transport::TransportPolicy;
use uuid::Uuid;

use super::chat::{message_columns, participant_scope};

/// The key of link row `$alias` of `chat_message_members` or
/// `group_transcript_entry_members`: how its member was read, as
/// [`CarriedRead::key`](pierre_core::models::CarriedRead::key) writes it, so a
/// statement asks only whether a row's key is one the reader's rule admitted
/// (carnet#1511 call 19). A coach's write onto the member is stored as
/// `coach` with `written` set and keyed `written` (call 35). Never NULL.
macro_rules! carried_read_key {
    ($alias:literal) => {
        concat!(
            "(CASE WHEN ",
            $alias,
            ".written THEN 'written' ELSE ",
            $alias,
            ".via_kind END || '|' || CAST(",
            $alias,
            ".member_user_id AS TEXT) || '|' || COALESCE(CAST(",
            $alias,
            ".via_group AS TEXT), '') || '|' || COALESCE(CAST(",
            $alias,
            ".via_coach AS TEXT), '') || '|' || CASE WHEN ",
            $alias,
            ".beyond_activities THEN 'beyond_activities' ELSE ",
            $alias,
            ".data_class END || '|' || COALESCE(",
            $alias,
            ".tier, ''))"
        )
    };
}
pub(crate) use carried_read_key;

/// `expr IN` the `count` placeholders bound from `$first` on, or `FALSE`
/// when there are none: whether a key is one of the keys a reader may read.
/// The count is all that is formatted; the keys bind as values.
pub(crate) fn key_in(expr: &str, first: usize, count: usize) -> String {
    if count == 0 {
        return "FALSE".to_owned();
    }
    let placeholders = (first..first + count)
        .map(|i| format!("${i}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!("{expr} IN ({placeholders})")
}

/// What of a conversation's rows a turn's prompt may replay (carnet#1174,
/// carnet#1422, carnet#1511 call 17, carnet#2041).
///
/// A row is about every member a row at or before it in the conversation
/// carries: a reply drawn from replayed history restates it, and so does
/// every reply drawn from that one. So a row replays only when it comes
/// before the first row carrying a read the replaying turn may not read
/// (`tainted_from`, decided by the caller from [`RowRead`]s). A row written
/// before carried reads existed names one member in `about_user_id`, and
/// replays only when that member is one of `readable_about`; and no such row
/// replays at all where `recorded_only` (a room, or a thread others read).
/// Only rows at or after the window's edge (`floor`) replay, and none of the
/// rows the window excludes (`excluded`: a read or an unknown mark whose
/// origin left it). The turn's own row always replays.
#[derive(Clone, Copy)]
pub struct MemberReplay<'reads> {
    /// The members a legacy row may be about and replay.
    pub readable_about: &'reads [Uuid],
    /// The first row carrying a read the turn may not read: no row at or
    /// after it replays.
    pub tainted_from: Option<&'reads str>,
    /// Whether no row but the turn's own replays: what the turn may read
    /// could not be decided.
    pub withhold_all: bool,
    /// Whether only rows written with their record replay: a room, or a
    /// thread others read, never replays a legacy row (call 17).
    pub recorded_only: bool,
    /// The turn's own row, which always replays.
    pub current: Option<&'reads str>,
    /// The oldest row of the replay window (carnet#2041): no row before it
    /// replays. `None` when the window holds the whole conversation.
    pub floor: Option<&'reads str>,
    /// The rows of the window that replay no more: a read or an unknown mark
    /// they carry began at a row that left the window, or at none.
    pub excluded: &'reads [String],
}

impl MemberReplay<'_> {
    /// A replay of rows about nobody, with no taint: what a caller that
    /// reads no member's rows asks for.
    #[must_use]
    pub const fn about_nobody() -> Self {
        Self {
            readable_about: &[],
            tainted_from: None,
            withhold_all: false,
            recorded_only: false,
            current: None,
            floor: None,
            excluded: &[],
        }
    }
}

// Ids only: what a turn may replay, never a row's content.
impl fmt::Debug for MemberReplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MemberReplay")
            .field("readable_about", &self.readable_about.len())
            .field("tainted_from", &self.tainted_from)
            .field("withhold_all", &self.withhold_all)
            .field("recorded_only", &self.recorded_only)
            .field("current", &self.current)
            .field("floor", &self.floor)
            .field("excluded", &self.excluded.len())
            .finish()
    }
}

/// What the replay window counts (carnet#2041).
///
/// It is the newest `limit` rows of a conversation under the filters that read
/// no member's data, the ones the prompt's history load applies before any
/// read is decided.
#[derive(Debug, Clone, Copy)]
pub struct WindowCount<'turn> {
    /// How many rows the window holds: the history load's limit.
    pub limit: i64,
    /// Where the turn's reply may go: a row stamped first-party only counts
    /// only on a turn that may read it (carnet#769).
    pub readable: TransportPolicy,
    /// Whether only rows written with their record count: a room, or a
    /// thread others read, replays no legacy row (carnet#1511 call 17).
    pub recorded_only: bool,
    /// The turn's own row, which always counts.
    pub current: Option<&'turn str>,
}

/// What of a thread's rows carrying member reads one reader is served on
/// their own screen, their export, or a durable read of the thread.
#[derive(Clone, Copy, Debug)]
pub struct ReadableReads<'reads> {
    /// The keys of the carried reads the reader may read
    /// ([`CarriedRead::key`](pierre_core::models::CarriedRead::key), or a
    /// legacy row's `about` key): a row carrying any other is withheld, with
    /// every platform row after it in its topic (carnet#1422).
    pub keys: &'reads [String],
    /// The reader, when a row they wrote keeps the peer reads it carries for
    /// them: a member's withdrawal never hides from its author what the room
    /// showed them (carnet#1511 call 20). A coach read is never exempt: the
    /// coach loses it with the member's consent (call 2).
    pub author: Option<Uuid>,
}

/// One read a conversation's row carries, by key, oldest first.
///
/// The key is a carried
/// read's ([`CarriedRead::key`](pierre_core::models::CarriedRead::key)), a
/// legacy row's `about` member ([`CarriedRead::legacy_about_key`]), the
/// row's author when another participant wrote it (`author|<id>`): their own
/// words, which a replay of the row reads (carnet#1511 R2), or an unknown
/// mark ([`UNATTRIBUTED_READ_KEY`], [`UNKNOWN_MARK_KEY`]).
///
/// [`CarriedRead::legacy_about_key`]: pierre_core::models::CarriedRead::legacy_about_key
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowRead {
    /// The row.
    pub message_id: String,
    /// When the row was written: with its id, its place in the conversation.
    pub at: Timestamp,
    /// The read it carries.
    pub key: String,
    /// Whether the row is a notice
    /// ([`NOTICE_FINISH_REASON`](pierre_core::models::NOTICE_FINISH_REASON)):
    /// shown, never replayed, so no later turn draws on what it carries
    /// (carnet#1937). The row's own readers still read it by its reads.
    pub notice: bool,
    /// The place of the row where the read was first made (carnet#2041): the
    /// row itself, or the one its link row names. `None` when that row is not
    /// in the conversation, which fails closed: the row replays no more.
    pub origin: Option<RowPlace>,
}

impl RowRead {
    /// The row's place in its conversation.
    #[must_use]
    pub fn place(&self) -> RowPlace {
        RowPlace {
            at: self.at,
            id: self.message_id.clone(),
        }
    }
}

/// The key prefix of a row's author when another participant wrote it.
pub const AUTHOR_READ_PREFIX: &str = "author|";

/// The key of a legacy platform row that may carry reads no row names.
///
/// Per carnet#1511 A8, such a row was written before rows carried their reads, naming no
/// member, by the platform (never a `user` row, the caller's own words, nor
/// a topic divider), in a conversation where a legacy row names a member
/// other than the reader. Such a row named its member only when its turn
/// read exactly one, so such a row may have drawn on several, and none can be
/// told. No reader's rule admits it: what it carries is unknown.
pub const UNATTRIBUTED_READ_KEY: &str = "unattributed|";

/// The key of a row carrying an unknown mark (carnet#2041). No reader's rule admits it.
///
/// It marks a row whose turn replayed one ([`UNATTRIBUTED_READ_KEY`], or a
/// row carrying this key), its origin the oldest it replayed; or a platform
/// row an old binary wrote after a legacy row whose reads no row names, which
/// may have replayed it without saying so, its origin itself.
pub const UNKNOWN_MARK_KEY: &str = "unknown|";

/// Whether the row `$alias` is a legacy platform row whose reads no row
/// names (carnet#1511 A8, [`UNATTRIBUTED_READ_KEY`]), for the reader `$2` of
/// conversation `$1`, `$divider` the divider stamp's placeholder (`$4` when
/// none is named).
macro_rules! unattributed_legacy {
    ($alias:literal) => {
        unattributed_legacy!($alias, "$4")
    };
    ($alias:literal, $divider:literal) => {
        concat!(
            $alias,
            ".audience_recorded = FALSE AND ",
            $alias,
            ".about_user_id IS NULL AND ",
            $alias,
            ".role <> 'user' AND COALESCE(",
            $alias,
            ".finish_reason, '') <> ",
            $divider,
            " AND EXISTS (SELECT 1 FROM chat_messages n \
                         WHERE n.conversation_id = $1 AND n.audience_recorded = FALSE \
                           AND n.about_user_id IS NOT NULL AND n.about_user_id <> $2)"
        )
    };
}

/// Whether the row `$alias` of conversation `$1` carries an unknown mark
/// ([`UNKNOWN_MARK_KEY`]) for the reader `$2`, `$divider` the divider stamp's
/// placeholder: the one its turn recorded (`unknown_origin_message_id`), or,
/// on a platform row written before marks were recorded (`unknown_recorded`
/// false), one by the transitional rule, when a legacy row whose reads no row
/// names comes before it ([`UNATTRIBUTED_READ_KEY`]).
macro_rules! unknown_marked {
    ($alias:literal, $divider:literal) => {
        concat!(
            "(",
            $alias,
            ".unknown_origin_message_id IS NOT NULL OR (",
            $alias,
            ".unknown_recorded = FALSE AND ",
            $alias,
            ".role <> 'user' AND COALESCE(",
            $alias,
            ".finish_reason, '') <> ",
            $divider,
            " AND EXISTS (SELECT 1 FROM chat_messages u WHERE u.conversation_id = $1 AND ",
            unattributed_legacy!("u", $divider),
            " AND (u.created_at, u.id) < (",
            $alias,
            ".created_at, ",
            $alias,
            ".id))))"
        )
    };
}

/// [`GET_RECENT_MESSAGES_SQL`] for a turn's prompt, under a
/// [`MemberReplay`]: a legacy row about a group member only when the member
/// is one of the `readable_about` ids bound from `$12` on (carnet#1174), with
/// none only legacy rows about nobody; no legacy row at all when `$9`
/// (`recorded_only`); no notice `$10`, which is shown but never replayed
/// (carnet#1937); no row at or after the tainted row `$6`, nor any
/// when `$8`, but the turn's own `$7` (carnet#1422); no row before the
/// window's edge `$11`, and none of the `excluded` ids bound after the
/// readable ones (carnet#2041). One placeholder per id, as
/// `users_by_ids_sql` binds its batch, so the ids bind through the codec on
/// both drivers: the counts are all that is formatted.
///
/// [`GET_RECENT_MESSAGES_SQL`]: super::chat::GET_RECENT_MESSAGES_SQL
pub(crate) fn recent_prompt_messages_sql(readable_about: usize, excluded: usize) -> String {
    let about = if readable_about == 0 {
        "m.about_user_id IS NULL".to_owned()
    } else {
        format!(
            "(m.about_user_id IS NULL OR {})",
            key_in("m.about_user_id", 12, readable_about)
        )
    };
    let excluded = key_in("m.id", 12 + readable_about, excluded);
    format!(
        "SELECT {} FROM chat_messages m \
         JOIN chat_conversations c ON m.conversation_id = c.id \
         JOIN conversation_participants p ON p.conversation_id = c.id \
         WHERE m.conversation_id = $1 AND (m.first_party_only = FALSE OR $5) AND {about} AND {} \
         AND COALESCE(m.finish_reason, '') <> $10 \
         AND (m.audience_recorded = TRUE OR NOT $9 OR m.id = $7) \
         AND (m.id = $7 OR ($6 IS NULL AND NOT $8) \
              OR (m.created_at, m.id) < (SELECT t.created_at, t.id FROM chat_messages t \
                                         WHERE t.id = $6 AND t.conversation_id = $1)) \
         AND (m.id = $7 OR $11 IS NULL \
              OR (m.created_at, m.id) >= (SELECT f.created_at, f.id FROM chat_messages f \
                                          WHERE f.id = $11 AND f.conversation_id = $1)) \
         AND (m.id = $7 OR NOT ({excluded})) \
         ORDER BY m.created_at DESC, m.id DESC \
         LIMIT $4",
        message_columns!(),
        participant_scope!(),
    )
}

/// The oldest of the newest `$4` + 1 rows of conversation `$1` the replay
/// window counts ([`WindowCount`], carnet#2041), for a participant: no row
/// stamped first-party only unless `$5`, no notice `$6`, no legacy row when
/// `$7` but the turn's own `$8`. No row when the conversation holds fewer:
/// the window then holds all of it.
pub(crate) const PROMPT_WINDOW_FLOOR_SQL: &str = concat!(
    "SELECT m.id AS id, m.created_at AS created_at FROM chat_messages m \
     JOIN chat_conversations c ON m.conversation_id = c.id \
     JOIN conversation_participants p ON p.conversation_id = c.id \
     WHERE m.conversation_id = $1 AND ",
    participant_scope!(),
    " AND (m.first_party_only = FALSE OR $5) \
     AND COALESCE(m.finish_reason, '') <> $6 \
     AND (m.audience_recorded = TRUE OR NOT $7 OR m.id = $8) \
     ORDER BY m.created_at DESC, m.id DESC \
     LIMIT 1 OFFSET $4"
);

/// The place of each of the `count` rows bound from `$4` on that conversation
/// `$1` holds, for a participant: a row it does not hold has none. The count
/// is all that is formatted.
pub(crate) fn row_places_sql(count: usize) -> String {
    format!(
        "SELECT m.id AS id, m.created_at AS created_at FROM chat_messages m \
         JOIN chat_conversations c ON m.conversation_id = c.id \
         JOIN conversation_participants p ON p.conversation_id = c.id \
         WHERE m.conversation_id = $1 AND {} AND {}",
        participant_scope!(),
        key_in("m.id", 4, count),
    )
}

/// Every read a conversation's rows carry, with the row's place and the row
/// its read began at (`rorigin`): its carried reads (`chat_message_members`,
/// the origin its link row names, else itself), the member a legacy row
/// names (`about_user_id`), and its author when the row is another
/// participant's (`$2` the reader). The union the replay walks and the
/// screen withholds by.
macro_rules! thread_row_reads {
    () => {
        concat!(
            "SELECT m.id AS rid, m.created_at AS rat, '",
            "about|",
            "' || CAST(m.about_user_id AS TEXT) AS rkey, 'about' AS rway, \
                    m.author_user_id AS rauthor, m.id AS rorigin \
             FROM chat_messages m \
             WHERE m.conversation_id = $1 AND m.about_user_id IS NOT NULL \
             UNION ALL \
             SELECT m.id AS rid, m.created_at AS rat, ",
            carried_read_key!("mm"),
            " AS rkey, mm.via_kind AS rway, m.author_user_id AS rauthor, \
                    COALESCE(mm.origin_message_id, m.id) AS rorigin \
             FROM chat_message_members mm JOIN chat_messages m ON m.id = mm.message_id \
             WHERE m.conversation_id = $1"
        )
    };
}

/// Every read a conversation's rows carry from the replay window's edge on
/// (`$5`, every row when it binds none), oldest first, for a participant
/// ([`RowRead`]), each with the place of the row it began at: the carried
/// reads, the member a legacy row names, the author of each row another
/// participant wrote, each legacy row whose reads no row names
/// ([`UNATTRIBUTED_READ_KEY`]), and each row carrying an unknown mark
/// ([`UNKNOWN_MARK_KEY`]), `$4` the divider stamp. A divider bounds no read
/// here (carnet#2041): a read holds while its origin is in the window.
pub(crate) const MEMBER_READS_SQL: &str = concat!(
    "SELECT r.rid AS message_id, r.rat AS rat, r.rkey AS rkey, \
            (SELECT x.finish_reason FROM chat_messages x WHERE x.id = r.rid) AS rfin, \
            o.id AS origin_id, o.created_at AS origin_at \
     FROM ( ",
    thread_row_reads!(),
    " UNION ALL \
     SELECT m.id AS rid, m.created_at AS rat, '",
    "author|",
    "' || CAST(m.author_user_id AS TEXT) AS rkey, 'author' AS rway, \
            m.author_user_id AS rauthor, m.id AS rorigin \
     FROM chat_messages m \
     WHERE m.conversation_id = $1 AND m.author_user_id IS NOT NULL \
       AND m.author_user_id <> $2 \
     UNION ALL \
     SELECT m.id AS rid, m.created_at AS rat, '",
    "unattributed|",
    "' AS rkey, 'unattributed' AS rway, m.author_user_id AS rauthor, m.id AS rorigin \
     FROM chat_messages m \
     WHERE m.conversation_id = $1 AND ",
    unattributed_legacy!("m"),
    " UNION ALL \
     SELECT m.id AS rid, m.created_at AS rat, '",
    "unknown|",
    "' AS rkey, 'unknown' AS rway, m.author_user_id AS rauthor, \
            COALESCE(m.unknown_origin_message_id, m.id) AS rorigin \
     FROM chat_messages m \
     WHERE m.conversation_id = $1 AND ",
    unknown_marked!("m", "$4"),
    " ) r \
     LEFT JOIN chat_messages o ON o.id = r.rorigin AND o.conversation_id = $1 \
     JOIN chat_conversations c ON c.id = $1 \
     JOIN conversation_participants p ON p.conversation_id = c.id \
     WHERE ($5 IS NULL \
            OR (r.rat, r.rid) >= (SELECT f.created_at, f.id FROM chat_messages f \
                                  WHERE f.id = $5 AND f.conversation_id = $1)) \
       AND ",
    participant_scope!(),
    " ORDER BY r.rat, r.rid, r.rkey"
);

/// The reads row `$4` of conversation `$1` carries itself, by key, for a
/// participant `$2`: its carried reads, its author when another participant
/// wrote it, and its unknown mark ([`UNKNOWN_MARK_KEY`]), recorded or by the
/// transitional rule, `$5` the divider stamp. Whatever the window holds
/// (carnet#2041): what a room's delivery and a tapped quick reply decide one
/// row by.
pub(crate) const MESSAGE_READS_SQL: &str = concat!(
    "SELECT ",
    carried_read_key!("mm"),
    " AS rkey FROM chat_message_members mm \
     JOIN chat_messages m ON m.id = mm.message_id \
     JOIN chat_conversations c ON c.id = m.conversation_id \
     JOIN conversation_participants p ON p.conversation_id = c.id \
     WHERE m.id = $4 AND m.conversation_id = $1 AND ",
    participant_scope!(),
    " UNION ALL \
     SELECT '",
    "author|",
    "' || CAST(m.author_user_id AS TEXT) AS rkey FROM chat_messages m \
     JOIN chat_conversations c ON c.id = m.conversation_id \
     JOIN conversation_participants p ON p.conversation_id = c.id \
     WHERE m.id = $4 AND m.conversation_id = $1 AND m.author_user_id IS NOT NULL \
       AND m.author_user_id <> $2 AND ",
    participant_scope!(),
    " UNION ALL \
     SELECT '",
    "unknown|",
    "' AS rkey FROM chat_messages m \
     JOIN chat_conversations c ON c.id = m.conversation_id \
     JOIN conversation_participants p ON p.conversation_id = c.id \
     WHERE m.id = $4 AND m.conversation_id = $1 AND ",
    participant_scope!(),
    " AND ",
    unknown_marked!("m", "$5")
);

/// The assistant rows of conversation `$1` that stored controls
/// (`content_blocks`), from the replay window's edge `$4` on (every row when
/// it binds none), newest first, for a participant: the rows a tapped quick
/// reply may have been offered by (carnet#2041).
pub(crate) const OFFERING_ROWS_SQL: &str = concat!(
    "SELECT ",
    message_columns!(),
    " FROM chat_messages m \
     JOIN chat_conversations c ON m.conversation_id = c.id \
     JOIN conversation_participants p ON p.conversation_id = c.id \
     WHERE m.conversation_id = $1 AND ",
    participant_scope!(),
    " AND m.role = 'assistant' AND m.content_blocks IS NOT NULL \
     AND ($4 IS NULL \
          OR (m.created_at, m.id) >= (SELECT f.created_at, f.id FROM chat_messages f \
                                      WHERE f.id = $4 AND f.conversation_id = $1)) \
     ORDER BY m.created_at DESC, m.id DESC"
);

/// Every read a conversation's rows carry, in any topic, by key, for a
/// participant: the reads whose readers decide what of the whole transcript
/// a reader is served.
pub(crate) const THREAD_READ_KEYS_SQL: &str = concat!(
    "SELECT DISTINCT r.rkey AS rkey FROM ( ",
    thread_row_reads!(),
    " ) r \
     JOIN chat_conversations c ON c.id = $1 \
     JOIN conversation_participants p ON p.conversation_id = c.id \
     WHERE ",
    participant_scope!()
);

/// Every row of the conversation `$1` its owner `$2` may file as durable
/// text, oldest first (carnet#1511 A20): the conversation is theirs (its
/// custodian), the row names no legacy member and carries no read of anyone
/// but them and the target `$5`, and either it was written with its record
/// (`audience_recorded`) by them (`author_user_id`, which is the sender for
/// the agent's reply too), or it was written before records existed, `$4`
/// says the owner never had anyone else's data within reach (no member
/// history), and no one else takes part in the thread, so its legacy rows are
/// theirs alone. Only rows from the window's edge `$6` on (every row when it
/// binds none) and through the row `$7` (every row when it binds none)
/// (carnet#2041). A row carrying an unknown mark, explicit or by the
/// transitional rule (`unknown|`, [`UNKNOWN_MARK_KEY`]), is not read: what it
/// drew on cannot be known; `$8` is the divider stamp.
pub(crate) const DURABLE_MESSAGES_SQL: &str = concat!(
    "SELECT ",
    message_columns!(),
    " FROM chat_messages m \
     JOIN chat_conversations c ON m.conversation_id = c.id \
     JOIN conversation_participants p ON p.conversation_id = c.id \
     WHERE m.conversation_id = $1 AND ",
    participant_scope!(),
    " AND c.user_id = $2 \
       AND ((m.audience_recorded = TRUE AND m.author_user_id = $2) \
            OR (m.audience_recorded = FALSE AND $4 \
                AND NOT EXISTS (SELECT 1 FROM conversation_participants o \
                                WHERE o.conversation_id = c.id AND o.user_id <> $2))) \
       AND m.about_user_id IS NULL \
       AND NOT EXISTS (SELECT 1 FROM chat_message_members mm \
                       WHERE mm.message_id = m.id AND mm.member_user_id <> $2 \
                         AND mm.member_user_id <> $5) \
       AND NOT ",
    unknown_marked!("m", "$8"),
    " AND ($6 IS NULL \
            OR (m.created_at, m.id) >= (SELECT f.created_at, f.id FROM chat_messages f \
                                        WHERE f.id = $6 AND f.conversation_id = $1)) \
       AND ($7 IS NULL \
            OR (m.created_at, m.id) <= (SELECT q.created_at, q.id FROM chat_messages q \
                                        WHERE q.id = $7 AND q.conversation_id = $1)) \
     ORDER BY m.created_at ASC, m.id ASC"
);

/// Which of a conversation's rows a durable read takes (carnet#1511 A20,
/// carnet#2041): the owner's own, carrying no read of anyone but them and
/// `target`, within a window.
#[derive(Debug, Clone, Copy)]
pub struct DurableRows<'rows> {
    /// The one member besides the owner a row's reads may name: the owner
    /// themselves for a read of their own words alone, or the account a
    /// clean room's write lands onto.
    pub target: Uuid,
    /// The window's oldest row: no row before it is read. `None` reads from
    /// the conversation's first.
    pub floor: Option<&'rows str>,
    /// The newest row read. `None` reads through the conversation's last.
    pub through: Option<&'rows str>,
    /// Whether a row written before its record existed is read: only for an
    /// owner who never had anyone else's data within reach.
    pub legacy: bool,
}

/// The conversation holding the row `$1`, for its participant `$2`.
pub(crate) const MESSAGE_CONVERSATION_SQL: &str = concat!(
    "SELECT m.conversation_id FROM chat_messages m \
     JOIN chat_conversations c ON c.id = m.conversation_id \
     JOIN conversation_participants p ON p.conversation_id = c.id \
     WHERE m.id = $1 AND ",
    participant_scope!(),
    " LIMIT 1"
);

/// Whether the row `m` restates a read its reader may not read: a row the
/// platform wrote (not a `user` row) that carries a read whose key is none of
/// the `count` keys bound from `$first` on, or comes after one in the same
/// topic, `$divider` the divider stamp. With `author` (`$author`), a peer or
/// thread read a row the reader wrote carries never withholds it (carnet#1511
/// call 20), and neither does the member a legacy row (written before its
/// record, `audience_recorded` false) names, from the conversation's owner:
/// a row written before records existed is its
/// custodian's (calls 11 and 17), so what it drew on is read by its custodian
/// as it was, never reinterpreted by a peer's withdrawal or the reader
/// leaving (call 20). The statement joins the conversation as `c`. The rule the prompt's replay applies (carnet#1422), over every
/// topic of a transcript instead of the newest: a reply restates the rows
/// before it until a divider starts the model over. What a participant typed
/// restates nothing the model read; the room words it quotes are shown or
/// withheld per reader on their own (`quote_reading`). One placeholder per
/// key; the count is all that is formatted.
pub(crate) fn withheld_member_taint(
    divider: usize,
    first: usize,
    count: usize,
    author: Option<usize>,
) -> String {
    let unreadable = format!("NOT {}", key_in("r.rkey", first, count));
    let exempt = author.map_or_else(String::new, |author| {
        format!(
            " AND NOT ((r.rway IN ('peer', 'thread') AND r.rauthor = ${author}) \
               OR (r.rway = 'about' AND c.user_id = ${author} \
                   AND EXISTS (SELECT 1 FROM chat_messages l \
                               WHERE l.id = r.rid AND l.audience_recorded = FALSE)))"
        )
    });
    format!(
        "EXISTS (SELECT 1 FROM ( {} ) r \
         WHERE {unreadable}{exempt} \
           AND m.role <> 'user' AND (r.rat, r.rid) <= (m.created_at, m.id) \
           AND NOT EXISTS (SELECT 1 FROM chat_messages d \
               WHERE d.conversation_id = $1 AND d.finish_reason = ${divider} \
                 AND (d.created_at, d.id) > (r.rat, r.rid) \
                 AND (d.created_at, d.id) <= (m.created_at, m.id)))",
        thread_row_reads!()
    )
}

/// Record read `$5`..`$10` (member, way, group, coach, class, tier) as one
/// the row `$4` carries (a training read beyond activities stored as
/// `training` with `beyond_activities`, carnet#1511 call 23; a write stored
/// as `coach` with `written`, call 35), first made at row `$11`, `NULL` for
/// this row (carnet#2041), for a participant of the conversation `$1` that
/// holds it. Nothing when the row is not theirs, or already carries the
/// member: the writer merges a member's reads into the strictest first
/// ([`CarriedReads::strictest_per_member`]).
///
/// [`CarriedReads::strictest_per_member`]: pierre_core::models::CarriedReads::strictest_per_member
pub(crate) const RECORD_MESSAGE_MEMBER_SQL: &str = concat!(
    "INSERT INTO chat_message_members \
     (message_id, member_user_id, via_kind, via_group, via_coach, data_class, tier, \
      beyond_activities, written, origin_message_id) \
     SELECT m.id, $5, CASE WHEN $6 = 'written' THEN 'coach' ELSE $6 END, $7, $8, \
            CASE WHEN $9 = 'beyond_activities' THEN 'training' ELSE $9 END, $10, \
            $9 = 'beyond_activities', $6 = 'written', $11 FROM chat_messages m \
     JOIN chat_conversations c ON m.conversation_id = c.id \
     JOIN conversation_participants p ON p.conversation_id = c.id \
     WHERE m.id = $4 AND m.conversation_id = $1 AND ",
    participant_scope!(),
    " ON CONFLICT (message_id, member_user_id) DO NOTHING"
);

/// Emit the member-row reads for one backend type: the bodies behind
/// [`ChatRepository::get_recent_prompt_messages`],
/// [`ChatRepository::list_member_reads`],
/// [`ChatRepository::list_thread_read_keys`] and the replay window's reads.
/// Invoked inside `impl_chat_repository!`, whose row parsers and helpers it
/// names unqualified, and whose shell must `use` this module's statements.
///
/// [`ChatRepository::get_recent_prompt_messages`]: super::chat::ChatRepository::get_recent_prompt_messages
/// [`ChatRepository::list_member_reads`]: super::chat::ChatRepository::list_member_reads
/// [`ChatRepository::list_thread_read_keys`]: super::chat::ChatRepository::list_thread_read_keys
macro_rules! impl_chat_member_rows {
    ($ty:ty, $ids:ident) => {
        impl $ty {
            /// The newest `limit` rows of a conversation a turn's prompt may replay,
            /// oldest first.
            async fn prompt_messages(
                &self,
                conversation_id: &str,
                user_id: &str,
                tenant_id: TenantId,
                limit: i64,
                readable: TransportPolicy,
                replay: MemberReplay<'_>,
            ) -> AppResult<Vec<MessageRecord>> {
                let sql =
                    recent_prompt_messages_sql(replay.readable_about.len(), replay.excluded.len());
                let mut query = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
                    .bind(conversation_id)
                    .bind($ids::bind_text(user_id)?)
                    .bind(tenant_id.to_string())
                    .bind(limit)
                    .bind(readable.is_first_party_only())
                    .bind(replay.tainted_from)
                    .bind(replay.current)
                    .bind(replay.withhold_all)
                    .bind(replay.recorded_only)
                    .bind(NOTICE_FINISH_REASON)
                    .bind(replay.floor);
                for member in replay.readable_about {
                    query = query.bind($ids::bind(*member));
                }
                for row in replay.excluded {
                    query = query.bind(row.as_str());
                }
                let rows = query.fetch_all(self.pool()).await.map_err(|e| {
                    AppError::database(format!("Failed to get the prompt's recent messages: {e}"))
                })?;
                // Newest first from the statement; chronological for the caller.
                let mut messages = rows
                    .iter()
                    .map(message_from_row)
                    .collect::<AppResult<Vec<_>>>()?;
                messages.reverse();
                Ok(messages)
            }

            /// The oldest row of the replay window, `None` when the
            /// conversation holds fewer rows than it counts.
            async fn window_floor(
                &self,
                conversation_id: &str,
                user_id: &str,
                tenant_id: TenantId,
                window: WindowCount<'_>,
            ) -> AppResult<Option<RowPlace>> {
                let row = sqlx::query(PROMPT_WINDOW_FLOOR_SQL)
                    .bind(conversation_id)
                    .bind($ids::bind_text(user_id)?)
                    .bind(tenant_id.to_string())
                    .bind(window.limit.saturating_sub(1).max(0))
                    .bind(window.readable.is_first_party_only())
                    .bind(NOTICE_FINISH_REASON)
                    .bind(window.recorded_only)
                    .bind(window.current)
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to find the replay window's edge: {e}"))
                    })?;
                row.as_ref().map(row_place).transpose()
            }

            /// The place of each of `ids` the conversation holds.
            async fn places_of_rows(
                &self,
                conversation_id: &str,
                user_id: &str,
                tenant_id: TenantId,
                ids: &[&str],
            ) -> AppResult<Vec<RowPlace>> {
                if ids.is_empty() {
                    return Ok(Vec::new());
                }
                let sql = row_places_sql(ids.len());
                let mut query = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
                    .bind(conversation_id)
                    .bind($ids::bind_text(user_id)?)
                    .bind(tenant_id.to_string());
                for id in ids {
                    query = query.bind(*id);
                }
                let rows = query.fetch_all(self.pool()).await.map_err(|e| {
                    AppError::database(format!("Failed to place a thread's rows: {e}"))
                })?;
                rows.iter().map(row_place).collect()
            }

            /// Every read a conversation's rows carry from the window's edge
            /// `from` on, oldest first, for a participant.
            async fn member_reads(
                &self,
                conversation_id: &str,
                user_id: &str,
                tenant_id: TenantId,
                from: Option<&str>,
            ) -> AppResult<Vec<RowRead>> {
                let rows = sqlx::query(MEMBER_READS_SQL)
                    .bind(conversation_id)
                    .bind($ids::bind_text(user_id)?)
                    .bind(tenant_id.to_string())
                    .bind(DIVIDER_FINISH_REASON)
                    .bind(from)
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to list a thread's member reads: {e}"))
                    })?;
                let column = |e: sqlx::Error| {
                    AppError::database(format!("Failed to read a thread's member read: {e}"))
                };
                rows.iter()
                    .map(|row| {
                        let finish_reason: Option<String> = row.try_get("rfin").map_err(column)?;
                        let origin_id: Option<String> = row.try_get("origin_id").map_err(column)?;
                        let origin_at: Option<Timestamp> =
                            row.try_get("origin_at").map_err(column)?;
                        Ok(RowRead {
                            message_id: row.try_get("message_id").map_err(column)?,
                            at: row.try_get("rat").map_err(column)?,
                            key: row.try_get("rkey").map_err(column)?,
                            notice: finish_reason.as_deref() == Some(NOTICE_FINISH_REASON),
                            origin: origin_id.zip(origin_at).map(|(id, at)| RowPlace { at, id }),
                        })
                    })
                    .collect()
            }

            /// The reads one row carries itself, its unknown mark among them,
            /// by key, for a participant.
            async fn message_reads(
                &self,
                conversation_id: &str,
                user_id: &str,
                tenant_id: TenantId,
                message_id: &str,
            ) -> AppResult<Vec<String>> {
                let rows = sqlx::query(MESSAGE_READS_SQL)
                    .bind(conversation_id)
                    .bind($ids::bind_text(user_id)?)
                    .bind(tenant_id.to_string())
                    .bind(message_id)
                    .bind(DIVIDER_FINISH_REASON)
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to list a row's member reads: {e}"))
                    })?;
                rows.iter()
                    .map(|row| {
                        row.try_get("rkey").map_err(|e| {
                            AppError::database(format!("Failed to read a row's member read: {e}"))
                        })
                    })
                    .collect()
            }

            /// The assistant rows that stored controls, from the window's
            /// edge `from` on, newest first, for a participant.
            async fn offering_rows(
                &self,
                conversation_id: &str,
                user_id: &str,
                tenant_id: TenantId,
                from: Option<&str>,
            ) -> AppResult<Vec<MessageRecord>> {
                let rows = sqlx::query(OFFERING_ROWS_SQL)
                    .bind(conversation_id)
                    .bind($ids::bind_text(user_id)?)
                    .bind(tenant_id.to_string())
                    .bind(from)
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to list a thread's offering rows: {e}"))
                    })?;
                rows.iter().map(message_from_row).collect()
            }

            /// Every read a conversation's rows carry, by key, for a
            /// participant.
            async fn thread_read_keys(
                &self,
                conversation_id: &str,
                user_id: &str,
                tenant_id: TenantId,
            ) -> AppResult<Vec<String>> {
                let rows = sqlx::query(THREAD_READ_KEYS_SQL)
                    .bind(conversation_id)
                    .bind($ids::bind_text(user_id)?)
                    .bind(tenant_id.to_string())
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!(
                            "Failed to list the reads a thread's rows carry: {e}"
                        ))
                    })?;
                rows.iter()
                    .map(|row| {
                        row.try_get("rkey").map_err(|e| {
                            AppError::database(format!("Failed to read a thread's read: {e}"))
                        })
                    })
                    .collect()
            }

            /// Every row of a conversation its owner may file as durable
            /// text, oldest first, as `rows` bounds them.
            async fn durable_messages(
                &self,
                conversation_id: &str,
                user_id: &str,
                tenant_id: TenantId,
                rows: DurableRows<'_>,
            ) -> AppResult<Vec<MessageRecord>> {
                let rows = sqlx::query(DURABLE_MESSAGES_SQL)
                    .bind(conversation_id)
                    .bind($ids::bind_text(user_id)?)
                    .bind(tenant_id.to_string())
                    .bind(rows.legacy)
                    .bind($ids::bind(rows.target))
                    .bind(rows.floor)
                    .bind(rows.through)
                    .bind(DIVIDER_FINISH_REASON)
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to read a thread's durable rows: {e}"))
                    })?;
                rows.iter().map(message_from_row).collect()
            }

            /// The conversation holding a row, for a participant of it.
            async fn conversation_of_message(
                &self,
                message_id: &str,
                user_id: &str,
                tenant_id: TenantId,
            ) -> AppResult<Option<String>> {
                let row = sqlx::query(MESSAGE_CONVERSATION_SQL)
                    .bind(message_id)
                    .bind($ids::bind_text(user_id)?)
                    .bind(tenant_id.to_string())
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to find a row's conversation: {e}"))
                    })?;
                row.map(|row| {
                    row.try_get("conversation_id").map_err(|e| {
                        AppError::database(format!("Failed to read a row's conversation: {e}"))
                    })
                })
                .transpose()
            }
        }
    };
}
pub(crate) use impl_chat_member_rows;
