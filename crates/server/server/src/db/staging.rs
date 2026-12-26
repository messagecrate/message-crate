//! The import's staging tables (`schema/sql/staging.sql`) and the promotion
//! of their rows into production: every statement that reads or writes
//! `staging_conversations`, `staging_participants`, `staging_messages`,
//! `staging_attachments`, `staging_tapbacks` and `staging_message_versions`,
//! and the temp id maps
//! (`_promote_conv_map`, `_promote_msg_map`, `_promote_mark_map`,
//! `_promote_edit_map`) the promotion joins through.
//!
//! `imports_api::staging` fills the tables and `imports_api::promote` runs
//! the promotion. Those stages sequence the statements, log them and keep
//! the counts, and hold no SQL (`docs/architecture/rules/http-api.md`,
//! API-131). A promotion statement reads a staging table and writes a
//! production one in the same `INSERT ... SELECT`, and it lives here rather
//! than with the production table, because the staging tables have no reader
//! but the import while the production tables have many (API-132).

use std::collections::HashMap;

use anyhow::{Context as _, Result};
use sqlx::query::Query;
use sqlx::sqlite::SqliteArguments;
use sqlx::{AssertSqlSafe, Row, SqlSafeStr, SqlStr, Sqlite, SqliteConnection};

use super::sql::{SQLITE_IN_CHUNK, max_rows_for_bind_limit, values_tuples};
use crate::models::StoredTime;

// ── Staging: what one import writes before promotion ─────────────────────

/// Clear one account's staging rows. Child rows go by CASCADE, and other
/// accounts are untouched.
///
/// # Errors
///
/// Returns an error when the delete fails.
pub async fn reset_for_account(conn: &mut SqliteConnection, account_id: i64) -> Result<()> {
    sqlx::query("DELETE FROM staging_conversations WHERE account_id = $1")
        .bind(account_id)
        .execute(&mut *conn)
        .await
        .context("clear the account's staged conversations")?;
    Ok(())
}

/// One conversation header as the import stages it.
pub struct StagingConversation<'a> {
    /// Owning account.
    pub account_id: i64,
    /// The thread's identity handle, already written to `handles`.
    pub chat_handle_id: i64,
    /// `one-to-one` or `group`.
    pub conversation_type: &'a str,
    /// Group label, when set.
    pub group_title: Option<&'a str>,
    /// The title's time: the latest timestamp among the conversation's
    /// messages, in the form `staging_messages.timestamp` holds, when it has
    /// a title and a message, else `None`. It decides the title when two
    /// copies of one conversation merge.
    pub group_title_at: Option<&'a StoredTime>,
    /// Name of the file the thread came from.
    pub source_file: &'a str,
}

/// Stage one conversation and return its staging id.
///
/// Two chat ids that differ as written can normalize to one handle, such as
/// `+15555550119` and `5555550119`. A conversation on a handle the account
/// has already staged in this import merges into that row, the way promote
/// merges into `conversations` on the same key, and the id returned is the
/// staged row's. The merged row keeps the title of the copy whose latest
/// message is later; a copy with no title never clears one, and on a tie
/// the staged title stays, as in [`upsert_conversations`]
/// (`docs/architecture/rules/contacts-identities-and-messages.md`,
/// CONTACT-37).
///
/// # Errors
///
/// Returns an error when the insert fails.
pub async fn insert_conversation(
    conn: &mut SqliteConnection,
    row: &StagingConversation<'_>,
) -> Result<i64> {
    // `group_title_at` is the latest message time of the copy that gave the
    // title, so a later copy with no title cannot hide a titled one that is
    // newer than the title held. Both columns take the same condition.
    // The rule and its reason: docs/architecture/rules/contacts-identities-and-messages.md,
    // CONTACT-37.
    sqlx::query_scalar(
        r"
        INSERT INTO staging_conversations (
            account_id, chat_handle_id, conversation_type, group_title, group_title_at,
            source_file
        ) VALUES ($1, $2, $3, $4, $5, $6)
        ON CONFLICT(account_id, chat_handle_id) DO UPDATE SET
            group_title = CASE WHEN
                excluded.group_title IS NOT NULL
                AND (staging_conversations.group_title IS NULL
                     OR COALESCE(excluded.group_title_at, '')
                        > COALESCE(staging_conversations.group_title_at, ''))
            THEN excluded.group_title ELSE staging_conversations.group_title END,
            group_title_at = CASE WHEN
                excluded.group_title IS NOT NULL
                AND (staging_conversations.group_title IS NULL
                     OR COALESCE(excluded.group_title_at, '')
                        > COALESCE(staging_conversations.group_title_at, ''))
            THEN excluded.group_title_at ELSE staging_conversations.group_title_at END
        RETURNING id
        ",
    )
    .bind(row.account_id)
    .bind(row.chat_handle_id)
    .bind(row.conversation_type)
    .bind(row.group_title)
    .bind(row.group_title_at)
    .bind(row.source_file)
    .fetch_one(&mut *conn)
    .await
    .context("stage a conversation")
}

/// The `sort_order` the next staged message of the conversation on
/// `chat_handle_id` takes: one past the largest that the account's
/// production conversation and its staged conversation on that handle hold,
/// or 0 when they hold none.
///
/// `sort_order` is a message's place in its conversation, not in the batch
/// that carried it. The Upload splits a long conversation across batches and an
/// append adds to one already stored, and the conversation is read back by
/// timestamp then `sort_order`, so a message staged later has to sort after
/// every stored message that shares its timestamp. The staged conversation
/// counts too, because a second conversation on the same handle in one
/// import merges into it ([`insert_conversation`]).
///
/// # Errors
///
/// Returns an error when the query fails.
pub async fn first_sort_order(
    conn: &mut SqliteConnection,
    account_id: i64,
    chat_handle_id: i64,
) -> Result<i64> {
    sqlx::query_scalar(
        r"
        SELECT COALESCE(MAX(sort_order) + 1, 0) FROM (
            SELECT m.sort_order
            FROM conversations c
            JOIN messages m ON m.conversation_id = c.id
            WHERE c.account_id = $1 AND c.chat_handle_id = $2
            UNION ALL
            SELECT m.sort_order
            FROM staging_conversations c
            JOIN staging_messages m ON m.conversation_id = c.id
            WHERE c.account_id = $1 AND c.chat_handle_id = $2
        )
        ",
    )
    .bind(account_id)
    .bind(chat_handle_id)
    .fetch_one(&mut *conn)
    .await
    .context("read the next sort order in a conversation")
}

/// Insert one staged participant, and say whether a row was added.
/// `handle_id` is the person's identity, an identity of type `other` holding
/// the name for a person the source named with no address; `name_alias` is
/// what this backup called them in this conversation.
///
/// A participant the conversation already holds adds nothing, the way
/// promote skips one on the same key. Two conversations that merge on one
/// handle ([`insert_conversation`]) both list the person they are with.
///
/// # Errors
///
/// Returns an error when the insert fails.
pub async fn insert_participant(
    conn: &mut SqliteConnection,
    conversation_id: i64,
    handle_id: i64,
    name_alias: Option<&str>,
) -> Result<bool> {
    let done = sqlx::query(
        r"
        INSERT INTO staging_participants (conversation_id, handle_id, name_alias)
        VALUES ($1, $2, $3)
        ON CONFLICT(conversation_id, handle_id) DO NOTHING
        ",
    )
    .bind(conversation_id)
    .bind(handle_id)
    .bind(name_alias)
    .execute(&mut *conn)
    .await
    .context("stage a participant")?;
    Ok(done.rows_affected() == 1)
}

/// One message row as the import stages it, its sender and owner already
/// resolved to handle ids and its body cleaned.
pub struct StagingMessage<'a> {
    /// Parent staging conversation.
    pub conversation_id: i64,
    /// Owning account.
    pub account_id: i64,
    /// Backup family that produced the row.
    pub source: &'a str,
    /// The message's id from the export; the import refuses a message
    /// without one.
    pub guid: &'a str,
    /// RFC 3339 UTC instant the message was sent.
    pub timestamp: &'a StoredTime,
    /// Whether the source recorded `timestamp` to the millisecond.
    pub time_precision: ir::TimePrecision,
    /// 1 when the account holder sent it.
    pub is_from_me: i64,
    /// Sender's handle id; `None` when unknown.
    pub sender_handle_id: Option<i64>,
    /// The account holder's own address on the message, as a handle id.
    pub owner_handle_id: Option<i64>,
    /// Per-message transport.
    pub service: Option<&'a str>,
    /// Subject line.
    pub subject: Option<&'a str>,
    /// Plain-text body.
    pub body: Option<&'a str>,
    /// 1 for a system bubble.
    pub is_announcement: i64,
    /// 1 for a reply, whether or not the message it quotes is named.
    pub is_reply: i64,
    /// The guid of the message a reply quotes, when it was in the export.
    pub reply_to_guid: Option<&'a str>,
    /// The part of the quoted message a reply answers.
    pub reply_to_part: Option<i64>,
    /// Deleted in the source app, Unsent, or `None` for neither.
    pub deletion: Option<ir::Deletion>,
    /// Stable order within the conversation when timestamps collide.
    pub sort_order: i64,
    /// Import run that staged the row.
    pub import_id: Option<i64>,
    /// When the backup the row was read from was made, in the form
    /// `timestamp` takes; `None` when its file did not say.
    pub backup_taken_at: Option<&'a StoredTime>,
}

/// One attachment row as the import stages it: the stored Asset's digest,
/// path and type when the file was stored, the record's own type and
/// missing reason when it was not.
pub struct StagingAttachment {
    /// Parent staging message.
    pub message_id: i64,
    /// Path inside the export.
    pub path: Option<String>,
    /// File name from the export.
    pub original_name: Option<String>,
    /// MIME type, when known.
    pub mime_type: Option<String>,
    /// 1 for a sticker.
    pub is_sticker: i64,
    /// OCR/ASR transcription, when the exporter produced one.
    pub transcription: Option<String>,
    /// Fingerprint of the stored bytes, when stored.
    pub sha256: Option<String>,
    /// Path under the account's assets root, when stored.
    pub assets_path: Option<String>,
    /// Size in bytes, when known.
    pub size_bytes: Option<i64>,
    /// Why the file is missing, when it is.
    pub missing_reason: Option<String>,
}

/// One tapback row as the import stages it, its sender resolved to a handle.
pub struct StagingTapback {
    /// Parent staging message.
    pub message_id: i64,
    /// Attachment part the reaction applies to.
    pub part_index: i64,
    /// Reaction type, e.g. `love`.
    pub kind: String,
    /// The emoji, for a custom reaction.
    pub emoji: Option<String>,
    /// 1 when the account holder reacted.
    pub is_from_me: i64,
    /// Reactor's handle id; `None` when unknown.
    pub sender_handle_id: Option<i64>,
    /// The reactor's name, set only for an incoming reaction whose source
    /// gave no address, so never together with a handle taken from the
    /// reactor's identity; see `TapbackRecord::sender_display_name`.
    pub sender_display_name: Option<String>,
}

/// One earlier version of one part of an edited message, as the import read
/// it from the conversation file, before it has a staging message id;
/// [`StagingEarlierVersion`] is its staging row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EarlierVersionRecord {
    /// The part of the message this version belongs to.
    pub part_index: i64,
    /// The part's text in this version; `None` when the source recorded the
    /// edit and not the text it replaced, as iMazing does.
    pub text: Option<String>,
    /// When this version was written, to the millisecond; `None` when the
    /// source does not record it.
    pub edited_at: Option<StoredTime>,
}

/// One earlier version of a staged message, as the import stages it.
pub struct StagingEarlierVersion<'a> {
    /// Parent staging message.
    pub message_id: i64,
    /// The part of the message the version belongs to.
    pub part_index: i64,
    /// The part's text in this version; `None` when the source recorded the
    /// edit and not the text it replaced.
    pub text: Option<&'a str>,
    /// When the version was written, in the form a message's timestamp
    /// takes; `None` when the source does not record it.
    pub edited_at: Option<&'a StoredTime>,
}

impl<'a> StagingEarlierVersion<'a> {
    /// The staging row of `version`, one earlier version of the staged
    /// message `message_id`.
    pub fn from_record(message_id: i64, version: &'a EarlierVersionRecord) -> Self {
        Self {
            message_id,
            part_index: version.part_index,
            text: version.text.as_deref(),
            edited_at: version.edited_at.as_ref(),
        }
    }
}

/// The key staging keeps one message row under
/// (`ix_staging_messages_account_source_guid`): one guid of one source in
/// one account.
#[derive(Debug, Clone, Copy)]
pub struct StagingMessageKey<'a> {
    /// The account the message is imported into.
    pub account_id: i64,
    /// The source the import stamps on the message.
    pub source: &'a str,
    /// The source's own id for the message.
    pub guid: &'a str,
}

/// The columns of an attachment row, in the order every attachment
/// statement here lists them and [`bind_attachments`] binds them.
/// `message_id` comes first ([`staged_by_production_message`]).
const ATTACHMENT_COLUMNS: &[&str] = &[
    "message_id",
    "path",
    "original_name",
    "mime_type",
    "is_sticker",
    "transcription",
    "sha256",
    "assets_path",
    "size_bytes",
    "missing_reason",
];

/// The columns of a tapback row, in the order every tapback statement here
/// lists them and [`bind_tapbacks`] binds them. `message_id` comes first
/// ([`staged_by_production_message`]).
const TAPBACK_COLUMNS: &[&str] = &[
    "message_id",
    "part_index",
    "kind",
    "emoji",
    "is_from_me",
    "sender_handle_id",
    "sender_display_name",
];

/// Bind counts, in lockstep with the `INSERT` column lists below.
const MESSAGE_BIND_COLUMNS: usize = 22;
const ATTACHMENT_BIND_COLUMNS: usize = ATTACHMENT_COLUMNS.len();
const TAPBACK_BIND_COLUMNS: usize = TAPBACK_COLUMNS.len();
const EARLIER_VERSION_BIND_COLUMNS: usize = 4;

/// The most message rows [`insert_messages`] takes in one statement.
pub fn message_chunk_rows() -> usize {
    max_rows_for_bind_limit(MESSAGE_BIND_COLUMNS).max(1)
}

/// Insert one chunk of message rows in one statement, at most
/// [`message_chunk_rows`] of them. Returns the new ids by sort order; a row
/// the insert skipped (duplicate guid) has no entry, so its children are not
/// attached to another message.
///
/// # Errors
///
/// Returns an error when the insert fails.
pub async fn insert_messages(
    conn: &mut SqliteConnection,
    rows: &[StagingMessage<'_>],
) -> Result<HashMap<i64, i64>> {
    let sql = format!(
        r"
        INSERT INTO staging_messages (
            conversation_id, account_id, source, guid, timestamp, time_precision, is_from_me,
            sender_handle_id, owner_handle_id, service, subject, body, is_announcement, is_reply,
            reply_to_guid, reply_to_part, deletion, sort_order, import_id, backup_taken_at,
            undated_deletion, undated_body
        ) VALUES {}
        ON CONFLICT DO NOTHING
        RETURNING id, sort_order
        ",
        values_tuples(rows.len(), MESSAGE_BIND_COLUMNS)
    );
    let mut q = sqlx::query(AssertSqlSafe(sql));
    for row in rows {
        q = q
            .bind(row.conversation_id)
            .bind(row.account_id)
            .bind(row.source)
            .bind(row.guid)
            .bind(row.timestamp)
            .bind(row.time_precision.as_str())
            .bind(row.is_from_me)
            .bind(row.sender_handle_id)
            .bind(row.owner_handle_id)
            .bind(row.service)
            .bind(row.subject)
            .bind(row.body)
            .bind(row.is_announcement)
            .bind(row.is_reply)
            .bind(row.reply_to_guid)
            .bind(row.reply_to_part)
            .bind(row.deletion.map(ir::Deletion::as_str))
            .bind(row.sort_order)
            .bind(row.import_id)
            .bind(row.backup_taken_at)
            .bind(
                row.deletion
                    .filter(|_| row.backup_taken_at.is_none())
                    .map(ir::Deletion::as_str),
            )
            .bind(row.backup_taken_at.is_none());
    }
    q.fetch_all(&mut *conn)
        .await
        .and_then(|rows| {
            rows.iter()
                .map(|row| Ok((row.try_get("sort_order")?, row.try_get("id")?)))
                .collect()
        })
        .context("stage a chunk of messages")
}

/// `q` with the [`ATTACHMENT_BIND_COLUMNS`] values of each of `rows` bound
/// in turn, in the order of [`ATTACHMENT_COLUMNS`].
fn bind_attachments<'q>(
    mut q: Query<'q, Sqlite, SqliteArguments>,
    rows: &'q [StagingAttachment],
) -> Query<'q, Sqlite, SqliteArguments> {
    for row in rows {
        q = q
            .bind(row.message_id)
            .bind(row.path.as_deref())
            .bind(row.original_name.as_deref())
            .bind(row.mime_type.as_deref())
            .bind(row.is_sticker)
            .bind(row.transcription.as_deref())
            .bind(row.sha256.as_deref())
            .bind(row.assets_path.as_deref())
            .bind(row.size_bytes)
            .bind(row.missing_reason.as_deref());
    }
    q
}

/// Insert attachment rows in chunks that fit the bind limit. Returns how
/// many were inserted.
///
/// # Errors
///
/// Returns an error when an insert fails.
pub async fn insert_attachments(
    conn: &mut SqliteConnection,
    rows: &[StagingAttachment],
) -> Result<u64> {
    let size = max_rows_for_bind_limit(ATTACHMENT_BIND_COLUMNS).max(1);
    let mut inserted = 0u64;
    for chunk in rows.chunks(size) {
        let sql = format!(
            r"
            INSERT INTO staging_attachments ({}) VALUES {}
            ",
            ATTACHMENT_COLUMNS.join(", "),
            values_tuples(chunk.len(), ATTACHMENT_BIND_COLUMNS)
        );
        bind_attachments(sqlx::query(AssertSqlSafe(sql)), chunk)
            .execute(&mut *conn)
            .await
            .context("stage a chunk of attachments")?;
        inserted += chunk.len() as u64;
    }
    Ok(inserted)
}

/// `q` with the [`TAPBACK_BIND_COLUMNS`] values of each of `rows` bound in
/// turn, in the order of [`TAPBACK_COLUMNS`].
fn bind_tapbacks<'q>(
    mut q: Query<'q, Sqlite, SqliteArguments>,
    rows: &'q [StagingTapback],
) -> Query<'q, Sqlite, SqliteArguments> {
    for row in rows {
        q = q
            .bind(row.message_id)
            .bind(row.part_index)
            .bind(&row.kind)
            .bind(row.emoji.as_deref())
            .bind(row.is_from_me)
            .bind(row.sender_handle_id)
            .bind(row.sender_display_name.as_deref());
    }
    q
}

/// Insert tapback rows in chunks that fit the bind limit. Returns how many
/// were inserted.
///
/// # Errors
///
/// Returns an error when an insert fails.
pub async fn insert_tapbacks(conn: &mut SqliteConnection, rows: &[StagingTapback]) -> Result<u64> {
    let size = max_rows_for_bind_limit(TAPBACK_BIND_COLUMNS).max(1);
    let mut inserted = 0u64;
    for chunk in rows.chunks(size) {
        let sql = format!(
            r"
            INSERT INTO staging_tapbacks ({}) VALUES {}
            ",
            TAPBACK_COLUMNS.join(", "),
            values_tuples(chunk.len(), TAPBACK_BIND_COLUMNS)
        );
        bind_tapbacks(sqlx::query(AssertSqlSafe(sql)), chunk)
            .execute(&mut *conn)
            .await
            .context("stage a chunk of reactions")?;
        inserted += chunk.len() as u64;
    }
    Ok(inserted)
}

/// Insert earlier-version rows in chunks that fit the bind limit, in the
/// order given, so their ids ascend in that order. Returns how many were
/// inserted.
///
/// # Errors
///
/// Returns an error when an insert fails.
pub async fn insert_earlier_versions(
    conn: &mut SqliteConnection,
    rows: &[StagingEarlierVersion<'_>],
) -> Result<u64> {
    let size = max_rows_for_bind_limit(EARLIER_VERSION_BIND_COLUMNS).max(1);
    let mut inserted = 0u64;
    for chunk in rows.chunks(size) {
        let sql = format!(
            r"
            INSERT INTO staging_message_versions (message_id, part_index, text, edited_at)
            VALUES {}
            ",
            values_tuples(chunk.len(), EARLIER_VERSION_BIND_COLUMNS)
        );
        let mut q = sqlx::query(AssertSqlSafe(sql));
        for row in chunk {
            q = q
                .bind(row.message_id)
                .bind(row.part_index)
                .bind(row.text)
                .bind(row.edited_at);
        }
        q.execute(&mut *conn)
            .await
            .context("stage a chunk of earlier versions")?;
        inserted += chunk.len() as u64;
    }
    Ok(inserted)
}

/// The id of the message staged under `key`, when one is.
///
/// # Errors
///
/// Returns an error when the query fails.
pub async fn staged_message_id(
    conn: &mut SqliteConnection,
    key: StagingMessageKey<'_>,
) -> Result<Option<i64>> {
    sqlx::query_scalar(
        "SELECT id FROM staging_messages WHERE account_id = $1 AND source = $2 AND guid = $3",
    )
    .bind(key.account_id)
    .bind(key.source)
    .bind(key.guid)
    .fetch_optional(&mut *conn)
    .await
    .context("find a staged message by its source and id")
}

/// The text of a second copy of a staged message from the same import:
/// what it gives the staged row when its text is taken.
pub struct StagedCopy<'a> {
    /// The copy's text.
    pub body: Option<&'a str>,
    /// The copy's earlier versions, in the order its file listed them.
    pub versions: &'a [EarlierVersionRecord],
    /// Whether the copy's file has no backup date.
    pub undated: bool,
}

/// What decides whether a second copy of a staged message gives its text:
/// when the backup the row was read from was made, and whether its text
/// came from a file without a date.
#[derive(sqlx::FromRow)]
pub struct StagedText {
    /// When the newest backup with a date the row was read from was made,
    /// or `None` when no copy's file said.
    pub backup_taken_at: Option<StoredTime>,
    /// Whether the row's text came from a copy from a file without a date
    /// (`staging_messages.undated_body`).
    #[sqlx(rename = "undated_body")]
    pub undated: bool,
}

/// [`StagedText`] of the staged message `staged`.
///
/// # Errors
///
/// Returns an error when the query fails.
pub async fn staged_text(conn: &mut SqliteConnection, staged: i64) -> Result<StagedText> {
    sqlx::query_as::<_, StagedText>(
        "SELECT backup_taken_at, undated_body FROM staging_messages WHERE id = $1",
    )
    .bind(staged)
    .fetch_one(&mut *conn)
    .await
    .context("read a staged message's backup date")
}

/// Give the staged message `staged` the mark `deletion` of another copy of
/// it from the same import, from the backup made at `backup_taken_at`, or
/// `None` for a file without a date, by the rule a later import of the copy
/// follows ([`copy_mark_sql`]), and that backup's date when it is the
/// later one ([`later_dated_backup_sql`]). Whether the mark stays one a
/// file without a date gave follows [`kept_undated_mark_sql`].
///
/// # Errors
///
/// Returns an error when the update fails.
pub async fn add_staged_copy_mark(
    conn: &mut SqliteConnection,
    staged: i64,
    deletion: Option<ir::Deletion>,
    backup_taken_at: Option<&StoredTime>,
) -> Result<()> {
    let undated_deletion = deletion.filter(|_| backup_taken_at.is_none());
    let copy = MarkSql {
        backup_taken_at: "$1",
        deletion: "$2",
        undated_deletion: "$3",
    };
    let held = MarkSql {
        backup_taken_at: "backup_taken_at",
        deletion: "deletion",
        undated_deletion: "undated_deletion",
    };
    let sql = format!(
        "UPDATE staging_messages \
         SET deletion = {mark}, \
             undated_deletion = {undated}, \
             backup_taken_at = CASE WHEN {later} THEN $1 ELSE backup_taken_at END \
         WHERE id = $4",
        mark = copy_mark_sql(&copy, &held),
        undated = kept_undated_mark_sql(&copy, &held),
        later = later_dated_backup_sql("$1", "backup_taken_at"),
    );
    sqlx::query(AssertSqlSafe(sql))
        .bind(backup_taken_at)
        .bind(deletion.map(ir::Deletion::as_str))
        .bind(undated_deletion.map(ir::Deletion::as_str))
        .bind(staged)
        .execute(&mut *conn)
        .await
        .context("update a staged message's deletion mark")?;
    Ok(())
}

/// Give the staged message `staged` the text and earlier versions of
/// `copy`, another copy of it from the same import, when that copy records
/// a later edit ([`later_edit_sql`]). Returns whether it did. The caller
/// uses it only when the backups' dates cannot decide the text
/// ([`later_backup`]); otherwise they decide ([`replace_staged_text`]).
///
/// Staging keeps one row per guid and skips a second copy, so without this
/// the copy staged first counted whatever its age: one import of an
/// earlier and a later backup of a new message could store the earlier
/// text (#1806). The staged row's versions are replaced, never added to,
/// so the message holds exactly the later copy's. The caller passes a
/// copy after the staged row's own versions are written.
///
/// # Errors
///
/// Returns an error when a statement fails.
pub async fn take_later_staged_copy(
    conn: &mut SqliteConnection,
    staged: i64,
    copy: &StagedCopy<'_>,
) -> Result<bool> {
    let n = i64::try_from(copy.versions.len())?;
    let newest = copy
        .versions
        .iter()
        .filter_map(|v| v.edited_at.as_ref())
        .max();
    let later: bool = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT {} FROM staging_message_versions WHERE message_id = $3",
        later_edit_sql("$1", "$2", "COUNT(*)", "MAX(edited_at)")
    )))
    .bind(n)
    .bind(newest)
    .bind(staged)
    .fetch_one(&mut *conn)
    .await
    .context("compare a copy's edits with a staged message's")?;
    if !later {
        return Ok(false);
    }
    replace_staged_text(conn, staged, copy).await?;
    Ok(true)
}

/// Note that the staged message `staged`'s text no longer rests on a file
/// without a date when `copy`, another copy of it from the same import from
/// the backup made at `backup_taken_at`, has the same text and earlier
/// versions and backs it ([`backs_undated_sql`]). The caller passes a copy
/// whose text it did not take, before the row takes the copy's date.
///
/// # Errors
///
/// Returns an error when the update fails.
pub async fn note_backed_staged_text(
    conn: &mut SqliteConnection,
    staged: i64,
    copy: &StagedCopy<'_>,
    backup_taken_at: &StoredTime,
) -> Result<()> {
    let sql = format!(
        "UPDATE staging_messages SET undated_body = 0 \
         WHERE id = $1 AND undated_body AND body IS $2 AND {backed} \
           AND {held_versions} = json($4)",
        backed = backs_undated_sql("$3", "backup_taken_at"),
        held_versions = versions_json_sql("staging_message_versions", "$1"),
    );
    sqlx::query(AssertSqlSafe(sql))
        .bind(staged)
        .bind(copy.body)
        .bind(backup_taken_at)
        .bind(versions_json(copy.versions))
        .execute(&mut *conn)
        .await
        .context("mark a staged message's text as backed by a dated backup")?;
    Ok(())
}

/// Give the staged message `staged` the text, the earlier versions, and
/// whether they came from a file without a date of `copy`, another copy of
/// it from the same import whose text the caller decided is the later one:
/// by the backups' dates ([`later_backup`]), so the copy staged first no
/// longer decides whatever its age (#1741, #1804), or by its later edit
/// ([`take_later_staged_copy`]).
///
/// # Errors
///
/// Returns an error when a statement fails.
pub async fn replace_staged_text(
    conn: &mut SqliteConnection,
    staged: i64,
    copy: &StagedCopy<'_>,
) -> Result<()> {
    sqlx::query("UPDATE staging_messages SET body = $1, undated_body = $2 WHERE id = $3")
        .bind(copy.body)
        .bind(copy.undated)
        .bind(staged)
        .execute(&mut *conn)
        .await
        .context("replace a staged message's text")?;
    sqlx::query("DELETE FROM staging_message_versions WHERE message_id = $1")
        .bind(staged)
        .execute(&mut *conn)
        .await
        .context("delete a staged message's earlier versions")?;
    let rows: Vec<StagingEarlierVersion<'_>> = copy
        .versions
        .iter()
        .map(|version| StagingEarlierVersion::from_record(staged, version))
        .collect();
    insert_earlier_versions(conn, &rows).await?;
    Ok(())
}

/// A `(SELECT ...)` of `rows` rows bound in turn, each with one value per
/// column of `columns` (such as [`ATTACHMENT_COLUMNS`]), under those
/// column names: the copies [`add_copy_attachments`] hands the shared
/// rules.
fn bound_rows_sql(columns: &[&str], rows: usize) -> String {
    let aliases: Vec<String> = columns
        .iter()
        .enumerate()
        .map(|(i, name)| format!("column{} AS {name}", i + 1))
        .collect();
    format!(
        "(SELECT {} FROM (VALUES {}))",
        aliases.join(", "),
        values_tuples(rows, columns.len())
    )
}

/// Add the attachments `rows` of another copy of a staged message from the
/// same import to that message, by the rule promotion adds a copy's
/// attachments to a stored message: a row stored without its file takes
/// the copy's file ([`fill_attachments_sql`]), a row with no file and no
/// size takes the copy's size ([`fill_attachment_sizes_sql`]), and a row
/// the message does not hold yet is inserted
/// ([`insert_new_attachments_sql`]). Every row's
/// `message_id` is the staged message's. Returns how many were inserted.
///
/// Staging keeps one row per guid and skips a second copy, so without this
/// one import of two backups kept only the first copy's attachments, while
/// two separate imports of them keep both (#1837). The caller passes one
/// copy at a time, after the staged row's own attachments are written, so
/// a third copy is compared with the second as a third import would be.
///
/// # Errors
///
/// Returns an error when a statement fails.
pub async fn add_copy_attachments(
    conn: &mut SqliteConnection,
    rows: &[StagingAttachment],
) -> Result<u64> {
    let size = max_rows_for_bind_limit(ATTACHMENT_BIND_COLUMNS).max(1);
    let mut inserted = 0u64;
    for chunk in rows.chunks(size) {
        let copies = bound_rows_sql(ATTACHMENT_COLUMNS, chunk.len());
        let fill = fill_attachments_sql("staging_attachments", &copies);
        bind_attachments(sqlx::query(fill), chunk)
            .execute(&mut *conn)
            .await
            .context("fill staged attachments from a copy")?;
        let sizes = fill_attachment_sizes_sql("staging_attachments", &copies);
        bind_attachments(sqlx::query(sizes), chunk)
            .execute(&mut *conn)
            .await
            .context("give staged attachments a copy's size")?;
        let insert = insert_new_attachments_sql("staging_attachments", &copies);
        inserted += bind_attachments(sqlx::query(insert), chunk)
            .execute(&mut *conn)
            .await
            .context("stage a copy's new attachments")?
            .rows_affected();
    }
    Ok(inserted)
}

/// Add the tapbacks `rows` of another copy of a staged message from the
/// same import to that message, skipping any the message holds already, by
/// the rule promotion adds a copy's tapbacks to a stored message
/// ([`insert_new_tapbacks_sql`]). Every row's `message_id` is the staged
/// message's. Returns how many were inserted. The caller passes one copy
/// at a time, as for [`add_copy_attachments`].
///
/// The copy goes into the temp table `_copy_tapbacks` first, in chunks
/// that fit the bind limit, and the rule then runs once over all of it: a
/// rule run per chunk would count a later chunk's reactions with no
/// reactor against the rows an earlier chunk added.
///
/// # Errors
///
/// Returns an error when a statement fails.
pub async fn add_copy_tapbacks(
    conn: &mut SqliteConnection,
    rows: &[StagingTapback],
) -> Result<u64> {
    if rows.is_empty() {
        return Ok(0);
    }
    let columns = TAPBACK_COLUMNS.join(", ");
    reset_temp_table(conn, "_copy_tapbacks", &columns).await?;
    let size = max_rows_for_bind_limit(TAPBACK_BIND_COLUMNS).max(1);
    for chunk in rows.chunks(size) {
        let sql = format!(
            "INSERT INTO _copy_tapbacks ({columns}) VALUES {}",
            values_tuples(chunk.len(), TAPBACK_BIND_COLUMNS)
        );
        bind_tapbacks(sqlx::query(AssertSqlSafe(sql)), chunk)
            .execute(&mut *conn)
            .await
            .context("hold a chunk of a copy's reactions")?;
    }
    let copies = format!("(SELECT {columns}, rowid AS seq FROM _copy_tapbacks)");
    Ok(
        sqlx::query(insert_new_tapbacks_sql("staging_tapbacks", &copies))
            .execute(&mut *conn)
            .await
            .context("stage a copy's new reactions")?
            .rows_affected(),
    )
}

// ── Promotion: staging rows into the production tables ───────────────────
//
// Every statement joins through `_promote_conv_map` or `_promote_msg_map`,
// temp tables mapping staging ids to production ids, which the map writers
// below fill in the order `imports_api::promote` calls them.

/// Create, or empty, a temp table mapping staging ids to production ids,
/// with the column definitions `extra_columns` after those two
/// ([`reset_temp_table`]).
async fn reset_id_map(
    conn: &mut SqliteConnection,
    table: &str,
    extra_columns: &[&str],
) -> Result<()> {
    let extra: String = extra_columns.iter().map(|c| format!(", {c}")).collect();
    reset_temp_table(
        conn,
        table,
        &format!("staging_id BIGINT PRIMARY KEY, prod_id BIGINT NOT NULL{extra}"),
    )
    .await
    .context("reset a promotion id map")
}

/// Create the temp table `table` with the column definitions `columns`,
/// or empty it when it exists. Two statements on purpose: one prepared
/// statement holds one command.
async fn reset_temp_table(conn: &mut SqliteConnection, table: &str, columns: &str) -> Result<()> {
    sqlx::query(AssertSqlSafe(format!(
        "CREATE TEMP TABLE IF NOT EXISTS {table} ({columns})"
    )))
    .execute(&mut *conn)
    .await
    .with_context(|| format!("create the temp table {table}"))?;
    sqlx::query(AssertSqlSafe(format!("DELETE FROM {table}")))
        .execute(&mut *conn)
        .await
        .with_context(|| format!("empty the temp table {table}"))?;
    Ok(())
}

/// How many conversations the account has staged.
///
/// # Errors
///
/// Returns an error when the count fails.
pub async fn count_staged_conversations(
    conn: &mut SqliteConnection,
    account_id: i64,
) -> Result<i64> {
    sqlx::query_scalar("SELECT COUNT(*) FROM staging_conversations WHERE account_id = $1")
        .bind(account_id)
        .fetch_one(&mut *conn)
        .await
        .context("count the account's staged conversations")
}

/// The highest `conversations.id`, or 0 in an empty table: the watermark
/// new rows land above.
///
/// # Errors
///
/// Returns an error when the query fails.
pub async fn max_conversation_id(conn: &mut SqliteConnection) -> Result<i64> {
    sqlx::query_scalar("SELECT COALESCE(MAX(id), 0) FROM conversations")
        .fetch_one(&mut *conn)
        .await
        .context("read the highest conversation id")
}

/// Upsert the account's staged conversations into `conversations`, keyed by
/// `(account_id, chat_handle_id)`. A row already there takes the staged
/// title when the copy that gave it ends later than the copy that gave its
/// own, or when it has no title; a staged row with no title never clears
/// one, and on a tie the stored title stays, as in [`insert_conversation`]
/// (`docs/architecture/rules/contacts-identities-and-messages.md`,
/// CONTACT-37).
///
/// # Errors
///
/// Returns an error when the statement fails.
pub async fn upsert_conversations(conn: &mut SqliteConnection, account_id: i64) -> Result<()> {
    // `group_title_at` is the latest message time of the copy that gave the
    // title, as in `insert_conversation`. Both columns take the same condition.
    // The rule and its reason: docs/architecture/rules/contacts-identities-and-messages.md,
    // CONTACT-37.
    sqlx::query(
        r"
        INSERT INTO conversations (
            account_id, chat_handle_id, conversation_type, group_title, group_title_at,
            source_file
        )
        SELECT
            account_id, chat_handle_id, conversation_type, group_title, group_title_at,
            source_file
        FROM staging_conversations
        WHERE account_id = $1
        ON CONFLICT(account_id, chat_handle_id) DO UPDATE SET
            conversation_type = excluded.conversation_type,
            group_title = CASE WHEN
                excluded.group_title IS NOT NULL
                AND (conversations.group_title IS NULL
                     OR COALESCE(excluded.group_title_at, '')
                        > COALESCE(conversations.group_title_at, ''))
            THEN excluded.group_title ELSE conversations.group_title END,
            group_title_at = CASE WHEN
                excluded.group_title IS NOT NULL
                AND (conversations.group_title IS NULL
                     OR COALESCE(excluded.group_title_at, '')
                        > COALESCE(conversations.group_title_at, ''))
            THEN excluded.group_title_at ELSE conversations.group_title_at END,
            source_file = excluded.source_file
        ",
    )
    .bind(account_id)
    .execute(&mut *conn)
    .await
    .context("promote the staged conversations")?;
    Ok(())
}

/// Write `_promote_conv_map`, the staging-to-production conversation id map
/// every later promotion statement joins through, from the rows
/// [`upsert_conversations`] just wrote.
///
/// # Errors
///
/// Returns an error when a statement fails.
pub async fn write_conversation_map(conn: &mut SqliteConnection, account_id: i64) -> Result<()> {
    reset_id_map(conn, "_promote_conv_map", &[]).await?;
    sqlx::query(
        r"
        INSERT INTO _promote_conv_map (staging_id, prod_id)
        SELECT sc.id, c.id
        FROM staging_conversations sc
        JOIN conversations c
          ON c.account_id = sc.account_id
         AND c.chat_handle_id = sc.chat_handle_id
        WHERE sc.account_id = $1
        ",
    )
    .bind(account_id)
    .execute(&mut *conn)
    .await
    .context("map staged conversations to their promoted ones")?;
    Ok(())
}

/// How many mapped conversations have a production id above `max_before`:
/// the ones this promotion created.
///
/// # Errors
///
/// Returns an error when the count fails.
pub async fn count_mapped_conversations_above(
    conn: &mut SqliteConnection,
    max_before: i64,
) -> Result<i64> {
    sqlx::query_scalar("SELECT COUNT(*) FROM _promote_conv_map WHERE prod_id > $1")
        .bind(max_before)
        .fetch_one(&mut *conn)
        .await
        .context("count the newly promoted conversations")
}

/// How many participants the account has staged.
///
/// # Errors
///
/// Returns an error when the count fails.
pub async fn count_staged_participants(
    conn: &mut SqliteConnection,
    account_id: i64,
) -> Result<i64> {
    sqlx::query_scalar(
        r"
        SELECT COUNT(*) FROM staging_participants
        WHERE conversation_id IN (
            SELECT id FROM staging_conversations WHERE account_id = $1
        )
        ",
    )
    .bind(account_id)
    .fetch_one(&mut *conn)
    .await
    .context("count the account's staged participants")
}

/// Insert the staged participants under their production conversations,
/// skipping any production already has. Returns how many were inserted.
///
/// # Errors
///
/// Returns an error when the statement fails.
pub async fn promote_participants(conn: &mut SqliteConnection) -> Result<u64> {
    Ok(sqlx::query(
        r"
        INSERT INTO participants (conversation_id, handle_id, name_alias)
        SELECT cm.prod_id, sp.handle_id, sp.name_alias
        FROM staging_participants sp
        JOIN _promote_conv_map cm ON cm.staging_id = sp.conversation_id
        ON CONFLICT DO NOTHING
        ",
    )
    .execute(&mut *conn)
    .await
    .context("promote the staged participants")?
    .rows_affected())
}

/// How many messages the account has staged.
///
/// # Errors
///
/// Returns an error when the count fails.
pub async fn count_staged_messages(conn: &mut SqliteConnection, account_id: i64) -> Result<i64> {
    sqlx::query_scalar(
        r"
        SELECT COUNT(*) FROM staging_messages
        WHERE conversation_id IN (
            SELECT id FROM staging_conversations WHERE account_id = $1
        )
        ",
    )
    .bind(account_id)
    .fetch_one(&mut *conn)
    .await
    .context("count the account's staged messages")
}

/// How many messages production holds, every account counted: what decides
/// whether the secondary indexes are cheaper to keep or to rebuild.
///
/// # Errors
///
/// Returns an error when the count fails.
pub async fn count_messages(conn: &mut SqliteConnection) -> Result<i64> {
    sqlx::query_scalar("SELECT COUNT(*) FROM messages")
        .fetch_one(&mut *conn)
        .await
        .context("count the messages")
}

/// The highest `messages.id`, or 0 in an empty table: the watermark new
/// rows land above.
///
/// # Errors
///
/// Returns an error when the query fails.
pub async fn max_message_id(conn: &mut SqliteConnection) -> Result<i64> {
    sqlx::query_scalar("SELECT COALESCE(MAX(id), 0) FROM messages")
        .fetch_one(&mut *conn)
        .await
        .context("read the highest message id")
}

/// The highest `attachments.id`, or 0 in an empty table: the watermark new
/// rows land above.
///
/// # Errors
///
/// Returns an error when the query fails.
async fn max_attachment_id(conn: &mut SqliteConnection) -> Result<i64> {
    sqlx::query_scalar("SELECT COALESCE(MAX(id), 0) FROM attachments")
        .fetch_one(&mut *conn)
        .await
        .context("read the highest attachment id")
}

/// The highest `message_versions.id`, or 0 when there is none. Every
/// version a promotion inserts lands above it.
///
/// # Errors
///
/// Returns an error when the query fails.
pub async fn max_earlier_version_id(conn: &mut SqliteConnection) -> Result<i64> {
    sqlx::query_scalar("SELECT COALESCE(MAX(id), 0) FROM message_versions")
        .fetch_one(&mut *conn)
        .await
        .context("read the highest earlier version id")
}

/// The bounds [`staged_message_id_bounds`] reads.
#[derive(Debug, Clone, Copy, sqlx::FromRow)]
pub struct StagedIdBounds {
    /// The lowest staged message id.
    pub low: Option<i64>,
    /// The highest staged message id.
    pub high: Option<i64>,
}

/// The lowest and highest staged message id under a mapped conversation,
/// each `None` when nothing is staged.
///
/// # Errors
///
/// Returns an error when the query fails.
pub async fn staged_message_id_bounds(
    conn: &mut SqliteConnection,
    account_id: i64,
) -> Result<StagedIdBounds> {
    sqlx::query_as::<_, StagedIdBounds>(
        r"
        SELECT MIN(sm.id) AS low, MAX(sm.id) AS high
        FROM staging_messages sm
        JOIN _promote_conv_map cm ON cm.staging_id = sm.conversation_id
        WHERE sm.account_id = $1
        ",
    )
    .bind(account_id)
    .fetch_one(&mut *conn)
    .await
    .context("read the range of staged message ids")
}

/// The column list and SELECT every staged-message insert shares; the caller
/// adds its WHERE tail and ordering. Rows are inserted in staging id order so
/// the production ids follow it, which the id-map zip relies on.
const INSERT_MESSAGES_FROM_STAGING: &str = r"
        INSERT INTO messages (
            conversation_id, account_id, source, guid, timestamp, time_precision, is_from_me,
            sender_handle_id, owner_handle_id, service, subject, body, is_announcement, is_reply,
            reply_to_guid, reply_to_part, deletion, sort_order, import_id, backup_taken_at,
            undated_deletion, undated_body
        )
        SELECT
            cm.prod_id, sm.account_id, sm.source, sm.guid, sm.timestamp, sm.time_precision,
            sm.is_from_me,
            sm.sender_handle_id, sm.owner_handle_id, sm.service, sm.subject, sm.body, sm.is_announcement, sm.is_reply,
            sm.reply_to_guid, sm.reply_to_part, sm.deletion, sm.sort_order, sm.import_id,
            sm.backup_taken_at, sm.undated_deletion, sm.undated_body
        FROM staging_messages sm
        JOIN _promote_conv_map cm ON cm.staging_id = sm.conversation_id
        WHERE sm.account_id = $1
";

/// The staged message ids the inserts above select, in the same order; the
/// caller adds the same WHERE tail.
const STAGED_MESSAGE_IDS: &str = r"
        SELECT sm.id
        FROM staging_messages sm
        JOIN _promote_conv_map cm ON cm.staging_id = sm.conversation_id
        WHERE sm.account_id = $1
";

const IN_ID_RANGE: &str = " AND sm.id > $2 AND sm.id <= $3 ORDER BY sm.id";

/// Insert every staged message with an id in `lo + 1..=hi` (replace mode:
/// each is new). Returns how many were inserted.
///
/// # Errors
///
/// Returns an error when the insert fails.
pub async fn promote_messages_in_range(
    conn: &mut SqliteConnection,
    account_id: i64,
    lo: i64,
    hi: i64,
) -> Result<u64> {
    let sql = format!("{INSERT_MESSAGES_FROM_STAGING}{IN_ID_RANGE}");
    Ok(sqlx::query(AssertSqlSafe(sql))
        .bind(account_id)
        .bind(lo)
        .bind(hi)
        .execute(&mut *conn)
        .await
        .context("promote a range of staged messages")?
        .rows_affected())
}

/// Insert the staged messages with an id in `lo + 1..=hi` (append mode),
/// skipping any whose guid production already holds through the unique index
/// `ix_messages_account_source_guid` with `ON CONFLICT DO NOTHING`.
/// (Correlated NOT EXISTS / JOIN anti-joins mis-plan onto
/// `ix_messages_source` and scan the whole source, 10s+ at 50k rows.)
/// Returns how many were inserted.
///
/// # Errors
///
/// Returns an error when the insert fails.
pub async fn promote_new_messages_in_range(
    conn: &mut SqliteConnection,
    account_id: i64,
    lo: i64,
    hi: i64,
) -> Result<u64> {
    let sql = format!("{INSERT_MESSAGES_FROM_STAGING}{IN_ID_RANGE} ON CONFLICT DO NOTHING");
    Ok(sqlx::query(AssertSqlSafe(sql))
        .bind(account_id)
        .bind(lo)
        .bind(hi)
        .execute(&mut *conn)
        .await
        .context("promote the new messages in a range of staged messages")?
        .rows_affected())
}

/// The staged message ids in `lo + 1..=hi`, in id order: the rows
/// [`promote_messages_in_range`] inserted, in the order it inserted them.
///
/// # Errors
///
/// Returns an error when the query fails.
pub async fn staged_message_ids_in_range(
    conn: &mut SqliteConnection,
    account_id: i64,
    lo: i64,
    hi: i64,
) -> Result<Vec<i64>> {
    let sql = format!("{STAGED_MESSAGE_IDS}{IN_ID_RANGE}");
    sqlx::query_scalar(AssertSqlSafe(sql))
        .bind(account_id)
        .bind(lo)
        .bind(hi)
        .fetch_all(&mut *conn)
        .await
        .context("read a range of staged message ids")
}

/// The account's production message ids above `max_before`, in id order:
/// the rows a promotion insert just added.
///
/// # Errors
///
/// Returns an error when the query fails.
pub async fn message_ids_above(
    conn: &mut SqliteConnection,
    account_id: i64,
    max_before: i64,
) -> Result<Vec<i64>> {
    sqlx::query_scalar("SELECT id FROM messages WHERE id > $1 AND account_id = $2 ORDER BY id")
        .bind(max_before)
        .bind(account_id)
        .fetch_all(&mut *conn)
        .await
        .context("read the account's messages added by the import")
}

/// Write `_promote_msg_map`, the staging-to-production message id map the
/// child-row statements join through: `pairs` first, then every row by
/// joining production on `(account, source, guid)`, which maps the
/// append-mode rows, the new ones and those skipped as duplicates alike.
///
/// # Errors
///
/// Returns an error when a statement fails.
pub async fn write_message_map(
    conn: &mut SqliteConnection,
    account_id: i64,
    pairs: &HashMap<i64, i64>,
) -> Result<()> {
    reset_id_map(conn, "_promote_msg_map", &[]).await?;
    let pairs: Vec<(i64, i64)> = pairs.iter().map(|(&s, &p)| (s, p)).collect();
    for chunk in pairs.chunks(SQLITE_IN_CHUNK) {
        let sql = format!(
            "INSERT INTO _promote_msg_map (staging_id, prod_id) VALUES {}",
            values_tuples(chunk.len(), 2)
        );
        let mut q = sqlx::query(AssertSqlSafe(sql));
        for &(staging_id, prod_id) in chunk {
            q = q.bind(staging_id).bind(prod_id);
        }
        q.execute(&mut *conn)
            .await
            .context("map a chunk of staged messages to their promoted ones")?;
    }
    sqlx::query(
        r"
        INSERT INTO _promote_msg_map (staging_id, prod_id)
        SELECT sm.id, m.id
        FROM staging_messages sm
        JOIN messages m
          ON m.account_id = sm.account_id
         AND m.source = sm.source
         AND m.guid = sm.guid
        JOIN _promote_conv_map cm ON cm.staging_id = sm.conversation_id
        WHERE sm.account_id = $1
        ON CONFLICT(staging_id) DO UPDATE SET prod_id = excluded.prod_id
        ",
    )
    .bind(account_id)
    .execute(&mut *conn)
    .await
    .context("map staged messages to the messages already held")?;
    Ok(())
}

/// Whether a staged copy of a message comes from a later backup than the
/// copy held, as an SQL expression over the two backups' dates `staged` and
/// `held`: true when both have a date and the staged one is later, false
/// when both have one and it is earlier, and NULL when either has none or
/// the two are equal. NULL means the dates cannot decide, and the caller
/// falls back on the rule for files without a date. Equal dates are the
/// same backup read again, where that rule changes nothing because the two
/// copies agree, or two reads of one Mac's `chat.db` that Messages did
/// not write between, where it takes a later edit as it would with no
/// dates.
///
/// The one rule for which of two copies of a message from one source gives
/// its text, for a stored message ([`write_edit_map`]) and, in Rust
/// ([`later_backup`]), for two copies staged in one import
/// (`imports_api::staging`). The caller treats a text that came from a file
/// without a date as undated whatever the row's date says (#1989).
///
/// Both dates have the one text form of a stored time, to the millisecond
/// (`models::utc_timestamp_text`), so the text orders as the time.
fn later_backup_sql(staged: &str, held: &str) -> String {
    format!(
        "CASE WHEN {staged} IS NOT NULL AND {held} IS NOT NULL AND {staged} <> {held} \
             THEN {staged} > {held} END"
    )
}

/// Whether a copy's backup, made at `copy`, is the newest with a date the
/// message has met, as an SQL expression over the two dates: true when the
/// copy has a date and the held row has none, or an earlier one. Such a
/// copy gives the message its date, and its mark under [`copy_mark_sql`].
/// A held row with no date has met only files without one, whose marks
/// and text the row keeps apart (`undated_deletion`, `undated_body`), so a
/// dated copy is the first word on the rest (#1989).
fn later_dated_backup_sql(copy: &str, held: &str) -> String {
    format!("({copy} IS NOT NULL AND ({held} IS NULL OR {copy} > {held}))")
}

/// Whether a dated copy that agrees with what a file without a date gave a
/// message, its mark ([`kept_undated_mark_sql`]) or its text, backs it, as an SQL expression over the
/// copy's backup date `copy` and the held one `held`: true when the copy's
/// backup is the newest with a date the message has met, or as new
/// ([`later_dated_backup_sql`]). The message then holds that part on the
/// dated backup's word, and the date rules decide it from then on, so one
/// file without a date does not leave a part undated for good once a dated
/// backup says the same (#1989). An older dated copy does not back it: the
/// part may have changed after that backup.
fn backs_undated_sql(copy: &str, held: &str) -> String {
    format!(
        "({later} OR {copy} = {held})",
        later = later_dated_backup_sql(copy, held)
    )
}

/// The mark a file without a date gave a message that it keeps after a copy
/// of it, as an SQL expression over the copy's and the held row's
/// [`MarkSql`]: the one rule for a stored message
/// ([`promote_deletion_marks`]) and for two copies staged in one import
/// ([`add_staged_copy_mark`]).
///
/// A copy's undated mark is kept, unless the newest dated backup the
/// message met already gives that mark and the copy brings no newer one: a
/// dated backup says it, so it is the dated backups' to decide. Without one,
/// a dated copy as new as the message's date or newer that carries the held
/// undated mark backs it in the same way ([`backs_undated_sql`]), and
/// otherwise the held undated mark stays. Either way one file without a
/// date does not leave a mark undated for good once a dated backup says the
/// same, in any file order (#1989).
fn kept_undated_mark_sql(copy: &MarkSql<'_>, held: &MarkSql<'_>) -> String {
    format!(
        "CASE \
             WHEN {copy_undated} IS NOT NULL THEN \
                 CASE WHEN {held_undated} IS NULL AND {held_at} IS NOT NULL \
                           AND {held_mark} IS {copy_undated} AND NOT {copy_later} \
                      THEN NULL ELSE {copy_undated} END \
             WHEN {backs} AND {copy_mark} IS {held_undated} THEN NULL \
             ELSE {held_undated} \
         END",
        copy_undated = copy.undated_deletion,
        held_undated = held.undated_deletion,
        held_at = held.backup_taken_at,
        held_mark = held.deletion,
        copy_mark = copy.deletion,
        copy_later = later_dated_backup_sql(copy.backup_taken_at, held.backup_taken_at),
        backs = backs_undated_sql(copy.backup_taken_at, held.backup_taken_at),
    )
}

/// One side's columns, or bound values, for [`copy_mark_sql`].
struct MarkSql<'a> {
    /// When its backup was made.
    backup_taken_at: &'a str,
    /// Its mark.
    deletion: &'a str,
    /// The mark a file without a date gave it.
    undated_deletion: &'a str,
}

/// The mark a message holds after a copy of it, as an SQL expression over
/// the copy's and the held row's [`MarkSql`]: the one rule for a stored
/// message ([`promote_deletion_marks`]) and for two copies staged in one
/// import ([`add_staged_copy_mark`]).
///
/// A mark a file without a date gave, the copy's or the one held, stands:
/// a backup that does not say when a message was deleted or unsent cannot
/// be outdated by one that does not carry the mark. Otherwise a copy from
/// a later backup ([`later_dated_backup_sql`]) gives its mark, mark or no
/// mark; a copy from the same backup date adds its mark when it carries
/// one; and a copy from an earlier backup changes nothing (#1741, #1989).
fn copy_mark_sql(copy: &MarkSql<'_>, held: &MarkSql<'_>) -> String {
    let later = later_dated_backup_sql(copy.backup_taken_at, held.backup_taken_at);
    format!(
        "CASE WHEN {later} OR ({copy_at} = {held_at} AND {copy_mark} IS NOT NULL) \
             THEN COALESCE({copy_undated}, {held_undated}, {copy_mark}) \
             ELSE COALESCE({copy_undated}, {held_undated}, {held_mark}) \
         END",
        copy_at = copy.backup_taken_at,
        held_at = held.backup_taken_at,
        copy_mark = copy.deletion,
        held_mark = held.deletion,
        copy_undated = copy.undated_deletion,
        held_undated = held.undated_deletion,
    )
}

/// Which of two copies of a message comes from the later backup, by
/// [`later_backup`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupOrder {
    /// The copy comes from a later backup.
    Later,
    /// The copy comes from an earlier backup.
    Earlier,
    /// Either copy has no date, the two dates are equal, or the held text
    /// came from a file without a date (#1989): the dates cannot decide,
    /// and the rules for files without one hold.
    Undecided,
}

/// [`later_backup_sql`]'s rule in Rust, for two copies of a message staged
/// in one import: whether the copy from the backup made at `staged` is
/// later than the copy held from the backup made at `held`.
#[must_use]
pub fn later_backup(staged: Option<&StoredTime>, held: Option<&StoredTime>) -> BackupOrder {
    match (staged, held) {
        (Some(staged), Some(held)) if staged > held => BackupOrder::Later,
        (Some(staged), Some(held)) if staged < held => BackupOrder::Earlier,
        _ => BackupOrder::Undecided,
    }
}

/// Give each stored message the mark its staged row gives it by
/// [`copy_mark_sql`], through `_promote_msg_map`, and the mark a file
/// without a date gave it that it keeps ([`kept_undated_mark_sql`]) as its
/// `undated_deletion`. An append-mode import skips a message production
/// already holds, so a message imported before it was deleted or unsent
/// takes the mark only here.
///
/// Each message whose mark changes is named in `_promote_mark_map`, so the
/// search index follows the mark when the promotion indexes
/// (`schema::index_messages_fts_from_promote_map`): a message marked Unsent
/// loses its index row, because it shows none of its text (#1758), and one
/// whose Unsent mark a later backup clears or turns into Deleted in the
/// source app has it written again. Returns how many messages changed.
///
/// # Errors
///
/// Returns an error when a statement fails.
pub async fn promote_deletion_marks(conn: &mut SqliteConnection) -> Result<u64> {
    reset_id_map(conn, "_promote_mark_map", &["deletion TEXT"]).await?;
    let staged = MarkSql {
        backup_taken_at: "sm.backup_taken_at",
        deletion: "sm.deletion",
        undated_deletion: "sm.undated_deletion",
    };
    let sql = format!(
        r"
        INSERT INTO _promote_mark_map (staging_id, prod_id, deletion)
        SELECT staging_id, prod_id, deletion
        FROM (
            SELECT mm.staging_id, mm.prod_id, m.deletion AS held, {mark} AS deletion
            FROM _promote_msg_map mm
            JOIN staging_messages sm ON sm.id = mm.staging_id
            JOIN messages m ON m.id = mm.prod_id
        )
        WHERE deletion IS NOT held
        ",
        mark = copy_mark_sql(
            &staged,
            &MarkSql {
                backup_taken_at: "m.backup_taken_at",
                deletion: "m.deletion",
                undated_deletion: "m.undated_deletion",
            },
        ),
    );
    sqlx::query(AssertSqlSafe(sql))
        .execute(&mut *conn)
        .await
        .context("map the deletion marks a promotion changes")?;
    // Before the mark changes: the rule reads the mark held.
    let undated = kept_undated_mark_sql(
        &staged,
        &MarkSql {
            backup_taken_at: "messages.backup_taken_at",
            deletion: "messages.deletion",
            undated_deletion: "messages.undated_deletion",
        },
    );
    sqlx::query(AssertSqlSafe(format!(
        r"
        UPDATE messages
        SET undated_deletion = {undated}
        FROM _promote_msg_map mm
        JOIN staging_messages sm ON sm.id = mm.staging_id
        WHERE messages.id = mm.prod_id
          AND messages.undated_deletion IS NOT {undated}
        "
    )))
    .execute(&mut *conn)
    .await
    .context("promote the undated deletion marks")?;
    let changed = sqlx::query(
        r"
        UPDATE messages
        SET deletion = pm.deletion
        FROM _promote_mark_map pm
        WHERE messages.id = pm.prod_id
        ",
    )
    .execute(&mut *conn)
    .await
    .context("promote the deletion marks")?
    .rows_affected();
    Ok(changed)
}

/// Give each stored message the backup date of its staged row when that
/// row comes from the newest backup with a date the message has met
/// ([`later_dated_backup_sql`]), after its mark and text were taken from
/// that row, so a later import compares with the backup the message now
/// reflects. A message that has met only files without a date keeps none.
///
/// First, a staged row from such a backup that has the text and earlier
/// versions a file without a date gave the message backs them
/// ([`backs_undated_sql`]): the message's `undated_body` is cleared. It runs
/// after the marks and edits, which compare with the date held before.
/// Returns how many messages took a date.
///
/// # Errors
///
/// Returns an error when the update fails.
pub async fn promote_backup_dates(conn: &mut SqliteConnection) -> Result<u64> {
    let backed = backs_undated_sql("sm.backup_taken_at", "messages.backup_taken_at");
    sqlx::query(AssertSqlSafe(format!(
        r"
        UPDATE messages
        SET undated_body = 0
        FROM _promote_msg_map mm
        JOIN staging_messages sm ON sm.id = mm.staging_id
        WHERE messages.id = mm.prod_id
          AND messages.undated_body
          AND NOT sm.undated_body
          AND sm.body IS messages.body
          AND {staged_versions} = {held_versions}
          AND {backed}
        ",
        staged_versions = versions_json_sql("staging_message_versions", "mm.staging_id"),
        held_versions = versions_json_sql("message_versions", "mm.prod_id"),
    )))
    .execute(&mut *conn)
    .await
    .context("mark promoted messages' text as backed by a dated backup")?;
    let sql = format!(
        r"
        UPDATE messages
        SET backup_taken_at = sm.backup_taken_at
        FROM _promote_msg_map mm
        JOIN staging_messages sm ON sm.id = mm.staging_id
        WHERE messages.id = mm.prod_id
          AND {later}
        ",
        later = later_dated_backup_sql("sm.backup_taken_at", "messages.backup_taken_at"),
    );
    Ok(sqlx::query(AssertSqlSafe(sql))
        .execute(&mut *conn)
        .await
        .context("promote the later backup dates")?
        .rows_affected())
}

/// Mark each stored message `milliseconds` when its staged row is and has
/// the same time: a whole-second copy and a millisecond copy whose time
/// ends in `.000` have one guid, so they are one message, and the source
/// did record its time to the millisecond, whichever copy was stored first
/// (#1923). A staged `seconds` row, or one at another time (a copy cut to
/// the second elsewhere that kept the guid), leaves the stored flag as it
/// is.
///
/// # Errors
///
/// Returns an error when the update fails.
pub async fn promote_time_precision(conn: &mut SqliteConnection) -> Result<()> {
    sqlx::query(
        r"
        UPDATE messages
        SET time_precision = sm.time_precision
        FROM _promote_msg_map mm
        JOIN staging_messages sm ON sm.id = mm.staging_id
        WHERE messages.id = mm.prod_id
          AND sm.time_precision = $1
          AND messages.time_precision != $1
          AND sm.timestamp = messages.timestamp
        ",
    )
    .bind(ir::TimePrecision::Milliseconds.as_str())
    .execute(&mut *conn)
    .await
    .context("promote the millisecond time precision")?;
    Ok(())
}

/// Mark the staged message `staged` `milliseconds` when it is at
/// `timestamp`, for another copy of it from the same import that is
/// `milliseconds` at that time: the staged-row form of
/// [`promote_time_precision`].
///
/// # Errors
///
/// Returns an error when the update fails.
pub async fn add_staged_copy_milliseconds(
    conn: &mut SqliteConnection,
    staged: i64,
    timestamp: &StoredTime,
) -> Result<()> {
    sqlx::query("UPDATE staging_messages SET time_precision = $1 WHERE id = $2 AND timestamp = $3")
        .bind(ir::TimePrecision::Milliseconds.as_str())
        .bind(staged)
        .bind(timestamp)
        .execute(&mut *conn)
        .await
        .context("mark a staged message's time as precise to the millisecond")?;
    Ok(())
}

/// Whether one copy of a message records a later edit than another, as an
/// SQL expression over four SQL values: the copy's earlier-version count
/// `n` and newest `edited_at` `newest`, and the other copy's `held_n` and
/// `held_newest`. It is the fallback for which of two copies of a message
/// gives its text when either copy's backup has no date, or the two dates
/// are equal: for a stored message ([`write_edit_map`]) and for two copies
/// staged in one import ([`take_later_staged_copy`]). Where the two backups
/// have different dates, [`later_backup_sql`] decides instead.
///
/// The copy is the later one when its newest earlier version is newer than
/// the other's, or as new and it lists more of them. When either side
/// records no times, the copy with more earlier versions saw more edits
/// and is the later one. The count alone misleads when times exist: a part
/// unsent after its edits loses its earlier versions, so a later backup can
/// list fewer than an earlier one. A copy that is not later, the same
/// backup read again or an earlier one, leaves the other as it is.
///
/// The newest earlier version is the edit before the last one: the time of
/// a part's last edit is recorded nowhere. So a later backup that differs
/// only by an unsent part, or by one edit after an unsend, can read as not
/// later (#1804), which is why the backups' dates decide wherever they can.
///
/// `edited_at` has the one text form of a stored time on both sides
/// (`models::utc_timestamp_text`), so the text orders as the time.
fn later_edit_sql(n: &str, newest: &str, held_n: &str, held_newest: &str) -> String {
    format!(
        "CASE \
             WHEN {newest} IS NOT NULL AND {held_newest} IS NOT NULL \
                 THEN {newest} > {held_newest} OR ({newest} = {held_newest} AND {n} > {held_n}) \
             ELSE {n} > {held_n} \
         END"
    )
}

/// Write `_promote_edit_map`: each message production held before this
/// promotion, those at or below `messages_before`, whose staged row gives
/// it a later text. Returns how many messages it names.
///
/// Each row says too whether the text itself changes (`body_changed`),
/// rather than only the earlier versions, because [`promote_later_edits`]
/// clears the content key of a message whose text changes.
///
/// When both backups have a date ([`later_backup_sql`]), a staged row from
/// a later backup gives its text and earlier versions whatever their times
/// say, when either differs from what the message holds (#1804); one from
/// an earlier backup gives nothing. When either has no date, the two are
/// equal, or either text came from a file without a date
/// (`undated_body`, #1989), the staged row gives them when it records a
/// later edit ([`later_edit_sql`]).
///
/// An append skips a message production already holds, so a later backup in
/// which it was edited again reaches it only here. A message has one staged
/// row: staging keeps one row per guid, the later copy when one import
/// carries two ([`replace_staged_text`], [`take_later_staged_copy`]).
///
/// # Errors
///
/// Returns an error when a statement fails.
pub async fn write_edit_map(conn: &mut SqliteConnection, messages_before: i64) -> Result<u64> {
    reset_id_map(
        conn,
        "_promote_edit_map",
        &["body_changed BOOLEAN NOT NULL"],
    )
    .await?;
    // A version list as one value, in the order its rows were written, so
    // two lists compare whole.
    let versions = versions_json_sql;
    let sql = format!(
        r"
        INSERT INTO _promote_edit_map (staging_id, prod_id, body_changed)
        SELECT staging_id, prod_id, body_changed
        FROM (
            SELECT
                mm.staging_id,
                mm.prod_id,
                CASE WHEN sm.undated_body OR m.undated_body THEN NULL ELSE {later_backup} END
                    AS later_backup,
                sm.body IS NOT m.body AS body_changed,
                sm.body IS NOT m.body
                    OR {staged_versions} IS NOT {held_versions} AS differs,
                sv.message_id IS NOT NULL AS has_versions,
                sv.n,
                sv.newest,
                (SELECT COUNT(*) FROM message_versions v WHERE v.message_id = mm.prod_id)
                    AS held_n,
                (SELECT MAX(v.edited_at) FROM message_versions v WHERE v.message_id = mm.prod_id)
                    AS held_newest
            FROM _promote_msg_map mm
            JOIN staging_messages sm ON sm.id = mm.staging_id
            JOIN messages m ON m.id = mm.prod_id
            LEFT JOIN (
                SELECT message_id, COUNT(*) AS n, MAX(edited_at) AS newest
                FROM staging_message_versions
                GROUP BY message_id
            ) sv ON sv.message_id = mm.staging_id
            WHERE mm.prod_id <= $1
        )
        WHERE CASE
            WHEN later_backup IS NOT NULL THEN later_backup AND differs
            ELSE has_versions AND {later_edit}
        END
        ",
        later_backup = later_backup_sql("sm.backup_taken_at", "m.backup_taken_at"),
        staged_versions = versions("staging_message_versions", "mm.staging_id"),
        held_versions = versions("message_versions", "mm.prod_id"),
        later_edit = later_edit_sql("n", "newest", "held_n", "held_newest"),
    );
    Ok(sqlx::query(AssertSqlSafe(sql))
        .bind(messages_before)
        .execute(&mut *conn)
        .await
        .context("map the messages with later edits")?
        .rows_affected())
}

/// The earlier versions of the message `id` in `table`
/// (`staging_message_versions` or `message_versions`) as one JSON value, in
/// the order their rows were written, so two lists compare whole.
fn versions_json_sql(table: &str, id: &str) -> String {
    format!(
        "(SELECT json_group_array(json_array(v.part_index, v.text, v.edited_at) ORDER BY v.id) \
          FROM {table} v WHERE v.message_id = {id})"
    )
}

/// `versions` in the form [`versions_json_sql`] gives, to bind.
fn versions_json(versions: &[EarlierVersionRecord]) -> String {
    serde_json::Value::Array(
        versions
            .iter()
            .map(|v| serde_json::json!([v.part_index, v.text, v.edited_at]))
            .collect(),
    )
    .to_string()
}

/// What [`promote_later_edits`] did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PromotedEdits {
    /// Stored messages that took the text of a later edit.
    pub messages: u64,
    /// Earlier versions those messages held, deleted for the staged ones.
    pub versions_removed: u64,
}

/// Give each message `_promote_edit_map` names the text of its staged row,
/// and delete the earlier versions it held, which
/// [`promote_earlier_versions`] then replaces with the staged ones. The
/// content key of a message whose text changes is cleared, because it
/// hashes the text: the content-key fill computes it again. A message given
/// only other earlier versions keeps its key, which does not hash them.
///
/// The versions' search entries are not touched here: the caller removes
/// them first (`schema::unindex_versions_of_edited_messages`), while the
/// rows still say which entries they are.
///
/// # Errors
///
/// Returns an error when a statement fails.
pub async fn promote_later_edits(conn: &mut SqliteConnection) -> Result<PromotedEdits> {
    let messages = sqlx::query(
        r"
        UPDATE messages
        SET content_key = CASE WHEN em.body_changed THEN NULL ELSE messages.content_key END,
            body = sm.body,
            undated_body = sm.undated_body
        FROM _promote_edit_map em
        JOIN staging_messages sm ON sm.id = em.staging_id
        WHERE messages.id = em.prod_id
        ",
    )
    .execute(&mut *conn)
    .await
    .context("promote the later edits' text")?
    .rows_affected();
    let versions_removed = sqlx::query(
        r"
        DELETE FROM message_versions
        WHERE message_id IN (SELECT prod_id FROM _promote_edit_map)
        ",
    )
    .execute(&mut *conn)
    .await
    .context("delete the earlier versions the later edits replace")?
    .rows_affected();
    Ok(PromotedEdits {
        messages,
        versions_removed,
    })
}

/// What [`promote_attachments`] did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PromotedAttachments {
    /// The highest attachment id before the insert: every row inserted is
    /// above it.
    pub attachments_before: i64,
    /// Production rows stored without a file that took the file from a
    /// staged row.
    pub filled: u64,
    /// New rows inserted.
    pub inserted: u64,
}

/// The statement that gives each attachment row of `held` stored without
/// its file the file of the same attachment in `copies`, where `copies`
/// is a table or `(SELECT ...)` with the [`ATTACHMENT_COLUMNS`] whose
/// `message_id` is a row of `held`'s message.
///
/// The one rule for when another copy of an attachment fills one in, for
/// a stored message ([`promote_attachments`]) and for two copies staged in
/// one import ([`add_copy_attachments`]): the two are the same attachment
/// when their message, path, original name and sticker flag match
/// ([`attachment_identity_sql`]), the held row has no file and the copy
/// has one. So importing again after the file turns up fills the row in
/// instead of adding a second one.
fn fill_attachments_sql(held: &str, copies: &str) -> SqlStr {
    let same = attachment_identity_sql("a", "f");
    AssertSqlSafe(format!(
        r"
        UPDATE {held} AS a
        SET sha256 = f.sha256,
            assets_path = f.assets_path,
            size_bytes = f.size_bytes,
            mime_type = COALESCE(f.mime_type, a.mime_type),
            missing_reason = NULL
        FROM {copies} AS f
        WHERE {same}
          AND f.path IS NOT NULL
          AND f.sha256 IS NOT NULL
          AND a.sha256 IS NULL
        "
    ))
    .into_sql_str()
}

/// The statement that inserts into `held` each attachment row of `copies`
/// that `held` does not hold yet, where `copies` is as
/// [`fill_attachments_sql`] takes it.
///
/// The one rule for when another copy of an attachment is new, for a
/// stored message ([`promote_attachments`]) and for two copies staged in
/// one import ([`add_copy_attachments`]): [`same_attachment_sql`].
fn insert_new_attachments_sql(held: &str, copies: &str) -> SqlStr {
    let columns = ATTACHMENT_COLUMNS.join(", ");
    let same = same_attachment_sql("a", "sa", held);
    AssertSqlSafe(format!(
        r"
        WITH {COPIES} AS (SELECT {columns} FROM {copies})
        INSERT INTO {held} ({columns})
        SELECT {columns}
        FROM {COPIES} AS sa
        WHERE NOT EXISTS (SELECT 1 FROM {held} a WHERE {same})
        "
    ))
    .into_sql_str()
}

/// The name [`insert_new_attachments_sql`] and
/// [`fill_attachment_sizes_sql`] give the copy's rows, so
/// [`same_attachment_sql`] can count them without binding them twice.
const COPIES: &str = "_attachment_copies";

/// True in SQL when the rows `a` and `sa` have the fields that say which
/// attachment of a message a row is: the message, path, original name and
/// sticker flag.
fn attachment_identity_sql(a: &str, sa: &str) -> String {
    format!(
        r"{a}.message_id = {sa}.message_id
          AND {a}.path IS NOT DISTINCT FROM {sa}.path
          AND {a}.original_name IS NOT DISTINCT FROM {sa}.original_name
          AND {a}.is_sticker = {sa}.is_sticker"
    )
}

/// True in SQL when the rows `a` and `sa`, which [`attachment_identity_sql`]
/// already matched, also match in every field but the size.
fn attachment_alike_sql(a: &str, sa: &str) -> String {
    format!(
        r"{a}.mime_type IS NOT DISTINCT FROM {sa}.mime_type
          AND {a}.transcription IS NOT DISTINCT FROM {sa}.transcription
          AND {a}.sha256 IS NOT DISTINCT FROM {sa}.sha256
          AND {a}.assets_path IS NOT DISTINCT FROM {sa}.assets_path
          AND {a}.missing_reason IS NOT DISTINCT FROM {sa}.missing_reason"
    )
}

/// True in SQL when the row `a` of `held` and the row `sa` of [`COPIES`]
/// are the same attachment.
///
/// One with a path is the same when [`attachment_identity_sql`] holds. One
/// without a path is the same only when every other field matches too.
/// The size is the one exception: where the message has one such
/// attachment in `held` and one in the copy, a size one of the two lacks
/// does not tell them apart, because a source that records no size does
/// not say the attachment is another one. WhatsApp attachments with no
/// file gained a size with wtsexporter `0.14.0-mc.2`, and without this a
/// backup imported before and again after held each of them twice. Where
/// the message has several such attachments alike, nothing says which
/// size belongs to which, so they are compared size and all.
fn same_attachment_sql(a: &str, sa: &str, held: &str) -> String {
    let identity = attachment_identity_sql(a, sa);
    let alike = attachment_alike_sql(a, sa);
    let only_one = |rows: &str| {
        format!(
            "(SELECT COUNT(*) FROM {rows} n WHERE {} AND {}) = 1",
            attachment_identity_sql("n", sa),
            attachment_alike_sql("n", sa)
        )
    };
    let (one_held, one_copy) = (only_one(held), only_one(COPIES));
    format!(
        r"{identity}
          AND (
              {sa}.path IS NOT NULL
              OR (
                  {alike}
                  AND (
                      {a}.size_bytes IS NOT DISTINCT FROM {sa}.size_bytes
                      OR (
                          ({a}.size_bytes IS NULL OR {sa}.size_bytes IS NULL)
                          AND {one_held}
                          AND {one_copy}
                      )
                  )
              )
          )"
    )
}

/// The statement that gives each attachment row of `held` that has no
/// path, no file and no size the size of the same attachment in `copies`
/// ([`same_attachment_sql`]), where `copies` is as [`fill_attachments_sql`]
/// takes it. It runs before [`insert_new_attachments_sql`], which then
/// finds the row held.
fn fill_attachment_sizes_sql(held: &str, copies: &str) -> SqlStr {
    let columns = ATTACHMENT_COLUMNS.join(", ");
    let same = same_attachment_sql("a", "f", held);
    AssertSqlSafe(format!(
        r"
        WITH {COPIES} AS (SELECT {columns} FROM {copies})
        UPDATE {held} AS a
        SET size_bytes = f.size_bytes
        FROM {COPIES} AS f
        WHERE {same}
          AND a.path IS NULL
          AND a.sha256 IS NULL
          AND a.size_bytes IS NULL
          AND f.size_bytes IS NOT NULL
        "
    ))
    .into_sql_str()
}

/// The statement that inserts into `held` the tapback rows of `copies`
/// that `held` does not hold yet, where `copies` is a table or
/// `(SELECT ...)` with the [`TAPBACK_COLUMNS`] and `seq`, whose
/// `message_id` is a row of `held`'s message. The one rule for when
/// another copy of a reaction is new, for a stored message
/// ([`promote_tapbacks`]) and for two copies staged in one import
/// ([`add_copy_tapbacks`]).
///
/// A reaction that names its reactor (a handle, a display name, or the
/// account holder) is new when no row of `held` matches it field for field.
/// A reaction with no reactor ([`NO_REACTOR`]) cannot be told from another
/// person's reaction with the same emoji, so those are counted instead:
/// per message, part, kind and emoji, the copy adds as many as it holds
/// above the count `held` has. A copy with fewer adds none and removes
/// none (#3112). iMazing writes only reactions with no reactor, and
/// WhatsApp writes one when the backup does not name who reacted.
///
/// `seq` orders the rows of `copies`, such as by the staging row's id. The
/// rows are numbered and inserted in that order, so readers that sort
/// reactions by id see the source's order.
fn insert_new_tapbacks_sql(held: &str, copies: &str) -> SqlStr {
    let columns = TAPBACK_COLUMNS.join(", ");
    // A row of `held` that matches the copy's row `st` field for field. A
    // copy's row with no reactor matches exactly the held rows with no
    // reactor, so the count below needs no test of its own.
    let same = r"
                t.message_id = st.message_id
                AND t.part_index = st.part_index
                AND t.kind = st.kind
                AND t.emoji IS NOT DISTINCT FROM st.emoji
                AND t.is_from_me = st.is_from_me
                AND t.sender_handle_id IS NOT DISTINCT FROM st.sender_handle_id
                AND t.sender_display_name IS NOT DISTINCT FROM st.sender_display_name";
    AssertSqlSafe(format!(
        r"
        INSERT INTO {held} ({columns})
        SELECT {columns}
        FROM (
            SELECT {columns},
                   seq,
                   {NO_REACTOR} AS no_reactor,
                   ROW_NUMBER() OVER (
                       PARTITION BY message_id, part_index, kind, emoji, {NO_REACTOR}
                       ORDER BY seq
                   ) AS nth
            FROM {copies}
        ) AS st
        WHERE CASE
            WHEN st.no_reactor
                THEN st.nth > (SELECT COUNT(*) FROM {held} t WHERE {same})
            ELSE NOT EXISTS (SELECT 1 FROM {held} t WHERE {same})
        END
        ORDER BY st.seq
        "
    ))
    .into_sql_str()
}

/// True in SQL for a tapback row that names no reactor: not the account
/// holder's, with no handle and no display name ([`insert_new_tapbacks_sql`]).
const NO_REACTOR: &str =
    "(is_from_me = 0 AND sender_handle_id IS NULL AND sender_display_name IS NULL)";

/// The rows of the staging table `table`, whose columns are `columns`
/// (such as [`ATTACHMENT_COLUMNS`]), each under its production message as
/// the shared rules ([`insert_new_attachments_sql`] and the others) take
/// them. `columns` starts with `message_id`, which becomes the production
/// message's id, so the columns keep their order. After them comes `seq`,
/// the staging row's id, which orders the rows ([`insert_new_tapbacks_sql`]).
fn staged_by_production_message(table: &str, columns: &[&str]) -> String {
    debug_assert_eq!(columns.first(), Some(&"message_id"));
    let rest: Vec<String> = columns[1..]
        .iter()
        .map(|name| format!("s.{name}"))
        .collect();
    format!(
        "(SELECT mm.prod_id AS message_id, {}, s.id AS seq \
          FROM {table} s JOIN _promote_msg_map mm ON mm.staging_id = s.message_id)",
        rest.join(", ")
    )
}

/// Insert the staged attachments under their production messages: fill in
/// the stored rows another copy has the file for
/// ([`fill_attachments_sql`]), give the rows with no file and no size the
/// size a copy has ([`fill_attachment_sizes_sql`]), then insert the rows
/// the message does not hold yet ([`insert_new_attachments_sql`]). Every
/// row it fills with a file or inserts
/// takes the Import Run of its staged message as its `import_id`, so the
/// server queues its Asset when the run ends
/// (`db::media_queue::queue_import_run`), even when an earlier run created
/// the message (#1946).
///
/// # Errors
///
/// Returns an error when a statement fails.
pub async fn promote_attachments(conn: &mut SqliteConnection) -> Result<PromotedAttachments> {
    let attachments_before = max_attachment_id(conn).await?;
    let staged = staged_by_production_message("staging_attachments", ATTACHMENT_COLUMNS);
    let filled_ids: Vec<i64> = sqlx::query_scalar(AssertSqlSafe(format!(
        "{} RETURNING id",
        fill_attachments_sql("attachments", &staged).as_str()
    )))
    .fetch_all(&mut *conn)
    .await
    .context("fill held attachments from staged copies")?;
    let filled = filled_ids.len() as u64;
    sqlx::query(fill_attachment_sizes_sql("attachments", &staged))
        .execute(&mut *conn)
        .await
        .context("give held attachments a staged copy's size")?;
    let inserted = sqlx::query(insert_new_attachments_sql("attachments", &staged))
        .execute(&mut *conn)
        .await
        .context("promote the new attachments")?
        .rows_affected();
    sqlx::query(
        r"
        UPDATE attachments
        SET import_id = sm.import_id
        FROM _promote_msg_map mm
        JOIN staging_messages sm ON sm.id = mm.staging_id
        WHERE mm.prod_id = attachments.message_id
          AND (attachments.id > $1 OR attachments.id IN (SELECT value FROM json_each($2)))
        ",
    )
    .bind(attachments_before)
    .bind(serde_json::to_string(&filled_ids)?)
    .execute(&mut *conn)
    .await
    .context("mark promoted attachments with their import")?;
    Ok(PromotedAttachments {
        attachments_before,
        filled,
        inserted,
    })
}

/// Insert the staged tapbacks under their production messages, skipping any
/// production already holds ([`insert_new_tapbacks_sql`]). Returns how
/// many were inserted.
///
/// # Errors
///
/// Returns an error when the statement fails.
pub async fn promote_tapbacks(conn: &mut SqliteConnection) -> Result<u64> {
    let staged = staged_by_production_message("staging_tapbacks", TAPBACK_COLUMNS);
    Ok(sqlx::query(insert_new_tapbacks_sql("tapbacks", &staged))
        .execute(&mut *conn)
        .await
        .context("promote the new reactions")?
        .rows_affected())
}

/// Insert the staged earlier versions under the production messages this
/// promotion inserted, those above `messages_before`, and under the stored
/// messages [`promote_later_edits`] gave a later text, in staging order.
///
/// Any other message production already held keeps the versions it has:
/// its staged row is the same backup read again or an earlier one, so its
/// versions are ones the message holds already or fewer.
/// Returns how many were inserted.
///
/// # Errors
///
/// Returns an error when the statement fails.
pub async fn promote_earlier_versions(
    conn: &mut SqliteConnection,
    messages_before: i64,
) -> Result<u64> {
    Ok(sqlx::query(
        r"
        INSERT INTO message_versions (message_id, part_index, text, edited_at)
        SELECT mm.prod_id, sv.part_index, sv.text, sv.edited_at
        FROM staging_message_versions sv
        JOIN _promote_msg_map mm ON mm.staging_id = sv.message_id
        WHERE mm.prod_id > $1
           OR mm.staging_id IN (SELECT staging_id FROM _promote_edit_map)
        ORDER BY sv.id
        ",
    )
    .bind(messages_before)
    .execute(&mut *conn)
    .await
    .context("promote the earlier versions")?
    .rows_affected())
}

#[cfg(test)]
mod tests;
