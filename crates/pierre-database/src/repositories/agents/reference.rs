// ABOUTME: What a write naming an agent reports when another write on the agent gets in its way
// ABOUTME: A foreign-key violation reads as the not-found an unknown agent gets, a deadlock as try again, never as a database fault
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Every write that names an agent checks first that the caller may, and an
//! agent deleted between the two is refused by the foreign key instead. The
//! caller sees one answer either way: there is no such agent. Two writes that
//! wait on each other are nobody's fault: the one `PostgreSQL` ends is told to
//! run again.

use pierre_core::errors::AppError;
use sqlx::error::DatabaseError;

/// Whether `error` is a foreign-key violation, as both drivers classify one.
pub(crate) fn is_reference_violation(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .is_some_and(DatabaseError::is_foreign_key_violation)
}

/// Whether `PostgreSQL` ended the statement to break a deadlock.
fn is_deadlock(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .and_then(DatabaseError::code)
        .is_some_and(|code| code == "40P01")
}

/// The refusal of a write another write on the same agent got in the way of:
/// the same one run again reads the rows as they now are.
pub(crate) fn agent_in_use() -> AppError {
    AppError::invalid_input("This agent was put to use while it was being changed: try again")
}

/// The error a statement of a multi-statement agent write reports: a deadlock
/// with another one is [`agent_in_use`], anything else a database fault.
pub(crate) fn agent_write_error(what: &str, error: &sqlx::Error) -> AppError {
    if is_deadlock(error) {
        agent_in_use()
    } else {
        AppError::database(format!("Failed to {what}: {error}"))
    }
}

/// The error a write naming the agent `agent_id` reports. Only for a statement
/// whose other references (the caller, their group) the writer has already
/// read, so a violation is the agent's.
pub(crate) fn agent_reference_error(what: &str, agent_id: &str, error: &sqlx::Error) -> AppError {
    if is_reference_violation(error) {
        AppError::not_found(format!("Coach {agent_id}"))
    } else {
        agent_write_error(what, error)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::borrow::Cow;
    use std::error::Error as StdError;
    use std::fmt;

    use pierre_core::errors::ErrorCode;
    use sqlx::error::ErrorKind;
    use sqlx::sqlite::SqlitePoolOptions;

    use super::*;

    /// The error a real engine answers a dangling reference with.
    pub(crate) async fn reference_violation() -> sqlx::Error {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql(
            "CREATE TABLE held (id TEXT PRIMARY KEY); \
             CREATE TABLE naming (held_id TEXT REFERENCES held(id));",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO naming (held_id) VALUES ('gone')")
            .execute(&pool)
            .await
            .expect_err("the reference dangles")
    }

    /// The error `PostgreSQL` answers the statement it ends a deadlock with:
    /// staging a real one needs that engine, and only its code is read.
    #[derive(Debug)]
    struct DeadlockVictim(&'static str);

    impl fmt::Display for DeadlockVictim {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(self.0)
        }
    }

    impl StdError for DeadlockVictim {}

    impl DatabaseError for DeadlockVictim {
        fn message(&self) -> &str {
            self.0
        }

        fn code(&self) -> Option<Cow<'_, str>> {
            Some(Cow::Borrowed("40P01"))
        }

        fn as_error(&self) -> &(dyn StdError + Send + Sync + 'static) {
            self
        }

        fn as_error_mut(&mut self) -> &mut (dyn StdError + Send + Sync + 'static) {
            self
        }

        fn into_error(self: Box<Self>) -> Box<dyn StdError + Send + Sync + 'static> {
            self
        }

        fn kind(&self) -> ErrorKind {
            ErrorKind::Other
        }
    }

    pub(crate) fn deadlock() -> sqlx::Error {
        sqlx::Error::Database(Box::new(DeadlockVictim("deadlock detected")))
    }

    #[tokio::test]
    async fn a_deadlock_is_told_to_try_again_and_a_fault_stays_one() {
        for refused in [
            agent_write_error("unassign coach", &deadlock()),
            agent_reference_error("bind coach", "a-1", &deadlock()),
        ] {
            assert_eq!(refused.code, ErrorCode::InvalidInput, "{refused}");
            assert!(refused.message.contains("try again"), "{refused}");
        }
        for fault in [reference_violation().await, sqlx::Error::PoolClosed] {
            let fault = agent_write_error("unassign coach", &fault);
            assert_eq!(fault.code, ErrorCode::DatabaseError, "{fault}");
        }
    }

    #[tokio::test]
    async fn a_deleted_agent_reads_as_not_found_and_a_fault_stays_one() {
        let gone = agent_reference_error("bind coach", "a-1", &reference_violation().await);
        assert_eq!(gone.code, ErrorCode::ResourceNotFound, "{gone}");
        let fault = agent_reference_error("bind coach", "a-1", &sqlx::Error::PoolClosed);
        assert_eq!(fault.code, ErrorCode::DatabaseError, "{fault}");
    }
}
