//! The subjects' image records (ADR 0055 decisions 1 and 6): one row per subject and digest, in
//! the table `images`. The unpacked tree is the driver's and shared by digest; a row names the
//! upload that receives its bytes while it is `receiving`.
//!
//! Every write of a row that answers an operation commits with the operation's terminal outcome
//! ([`Store::complete_with`]), so a record and the answer that reports it never disagree.

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension as _, TransactionBehavior, params};
use substrate_wire::{ErrorDetail, Image, ImageAbsence, ImageState, OperationOutcome};

use crate::{Scope, Store, StoreError, to_i64, to_u64};

/// One subject's record and the driver's key of its upload while it is `receiving`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageRecord {
    pub image: Image,
    /// The key the driver receives this image's bytes under; `None` once `available`.
    pub upload: Option<String>,
}

/// A `receiving` record whose upload outlived `IMAGE_RECEIVE_TTL_MS`, or one a restart orphaned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaleImage {
    pub scope: Scope,
    pub digest: String,
    pub upload: Option<String>,
}

/// What a create or a complete is admitted against (ADR 0055 decision 6 and its amendment of
/// 2026-11-28). Every record is charged on its own, whether or not another record names the same
/// digest: a `receiving` record its declared `size_bytes`, an `available` one the unpacked bytes
/// the unpacker counted. So the subject's figures depend on its own records alone, and the
/// deployment's on the count and the charge of every record, never on which digests they share.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageUsage {
    /// The subject's `receiving` records.
    pub subject_receiving: u64,
    /// The subject's records, both states.
    pub subject_records: u64,
    /// The bytes charged to the subject's records.
    pub subject_bytes: u64,
    /// The deployment's records, of every subject.
    pub deployment_records: u64,
    /// The bytes charged to the deployment's records.
    pub deployment_bytes: u64,
}

/// The bytes one record is charged: its declared size while `receiving`, its unpacked bytes once
/// `available` (its declared size where the record states none).
const CHARGE: &str = "CASE state WHEN 'available' THEN COALESCE(unpacked_bytes, size_bytes) \
                      ELSE size_bytes END";

pub(crate) fn migrate_images(connection: &Connection) -> Result<(), StoreError> {
    connection.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS images (
            deployment TEXT NOT NULL,
            subject TEXT NOT NULL,
            digest TEXT NOT NULL CHECK (length(digest) = 71),
            state TEXT NOT NULL CHECK (state IN ('receiving','available')),
            size_bytes INTEGER NOT NULL CHECK (size_bytes > 0),
            received_bytes INTEGER NOT NULL
                CHECK (received_bytes >= 0 AND received_bytes <= size_bytes),
            entries INTEGER CHECK (entries IS NULL OR entries >= 0),
            unpacked_bytes INTEGER CHECK (unpacked_bytes IS NULL OR unpacked_bytes >= 0),
            upload TEXT CHECK (upload IS NULL OR length(upload) > 0),
            created_at TEXT NOT NULL,
            created_at_ms INTEGER NOT NULL,
            PRIMARY KEY (deployment, subject, digest)
        ) WITHOUT ROWID;
        CREATE INDEX IF NOT EXISTS images_by_digest ON images (deployment, digest);
        CREATE INDEX IF NOT EXISTS images_receiving ON images (state, created_at_ms);
        ",
    )?;
    Ok(())
}

fn parse_state(value: &str) -> Result<ImageState, StoreError> {
    match value {
        "receiving" => Ok(ImageState::Receiving),
        "available" => Ok(ImageState::Available),
        other => Err(StoreError::Json(serde_json::Error::io(
            std::io::Error::other(format!("image state {other}")),
        ))),
    }
}

fn optional_u64(value: Option<i64>) -> Result<Option<u64>, StoreError> {
    value.map(to_u64).transpose()
}

fn optional_i64(value: Option<u64>) -> Result<Option<i64>, StoreError> {
    value.map(to_i64).transpose()
}

const COLUMNS: &str = "digest, state, size_bytes, received_bytes, entries, unpacked_bytes, \
                       upload, created_at";

fn read_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawRecord> {
    Ok(RawRecord {
        digest: row.get(0)?,
        state: row.get(1)?,
        size_bytes: row.get(2)?,
        received_bytes: row.get(3)?,
        entries: row.get(4)?,
        unpacked_bytes: row.get(5)?,
        upload: row.get(6)?,
        created_at: row.get(7)?,
    })
}

struct RawRecord {
    digest: String,
    state: String,
    size_bytes: i64,
    received_bytes: i64,
    entries: Option<i64>,
    unpacked_bytes: Option<i64>,
    upload: Option<String>,
    created_at: String,
}

impl RawRecord {
    fn into_record(self) -> Result<ImageRecord, StoreError> {
        Ok(ImageRecord {
            image: Image {
                digest: self.digest,
                state: parse_state(&self.state)?,
                size_bytes: to_u64(self.size_bytes)?,
                received_bytes: to_u64(self.received_bytes)?,
                entries: optional_u64(self.entries)?,
                unpacked_bytes: optional_u64(self.unpacked_bytes)?,
                created_at: self.created_at.parse::<DateTime<Utc>>()?,
            },
            upload: self.upload,
        })
    }
}

fn load(
    connection: &Connection,
    scope: &Scope,
    digest: &str,
) -> Result<Option<ImageRecord>, StoreError> {
    connection
        .query_row(
            &format!(
                "SELECT {COLUMNS} FROM images WHERE deployment = ?1 AND subject = ?2 AND digest = ?3"
            ),
            params![scope.deployment, scope.subject, digest],
            read_record,
        )
        .optional()?
        .map(RawRecord::into_record)
        .transpose()
}

fn success(result: &impl serde::Serialize) -> Result<OperationOutcome, StoreError> {
    Ok(OperationOutcome::Success {
        result: serde_json::to_value(result)?,
    })
}

impl Store {
    /// The subject's record of `digest`.
    pub fn image(&self, scope: &Scope, digest: &str) -> Result<Option<ImageRecord>, StoreError> {
        load(&self.connection.lock(), scope, digest)
    }

    /// Every record of the subject, in digest order.
    pub fn images(&self, scope: &Scope) -> Result<Vec<Image>, StoreError> {
        let connection = self.connection.lock();
        let mut statement = connection.prepare(&format!(
            "SELECT {COLUMNS} FROM images WHERE deployment = ?1 AND subject = ?2 ORDER BY digest"
        ))?;
        statement
            .query_map(params![scope.deployment, scope.subject], read_record)?
            .map(|raw| {
                raw.map_err(StoreError::from)
                    .and_then(RawRecord::into_record)
            })
            .map(|record| record.map(|record| record.image))
            .collect()
    }

    /// What a create or a complete of `digest` by the subject is admitted against: every record
    /// of the deployment but the subject's own record of `digest`, which the caller charges as it
    /// would stand after the operation.
    pub fn image_usage(&self, scope: &Scope, digest: &str) -> Result<ImageUsage, StoreError> {
        let connection = self.connection.lock();
        let (
            subject_receiving,
            subject_records,
            subject_bytes,
            deployment_records,
            deployment_bytes,
        ): (i64, i64, i64, i64, i64) = connection.query_row(
            &format!(
                "SELECT
                     COALESCE(SUM(subject = ?2 AND state = 'receiving'), 0),
                     COALESCE(SUM(subject = ?2), 0),
                     COALESCE(SUM(CASE WHEN subject = ?2 THEN {CHARGE} ELSE 0 END), 0),
                     COUNT(*),
                     COALESCE(SUM({CHARGE}), 0)
                 FROM images
                 WHERE deployment = ?1 AND NOT (subject = ?2 AND digest = ?3)"
            ),
            params![scope.deployment, scope.subject, digest],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )?;
        Ok(ImageUsage {
            subject_receiving: to_u64(subject_receiving)?,
            subject_records: to_u64(subject_records)?,
            subject_bytes: to_u64(subject_bytes)?,
            deployment_records: to_u64(deployment_records)?,
            deployment_bytes: to_u64(deployment_bytes)?,
        })
    }

    /// What another `available` record of `digest` in the deployment states the unpack created:
    /// an upload that reused a published tree states the same.
    pub fn image_unpacked_elsewhere(
        &self,
        scope: &Scope,
        digest: &str,
    ) -> Result<Option<(u64, u64)>, StoreError> {
        let connection = self.connection.lock();
        connection
            .query_row(
                "SELECT entries, unpacked_bytes FROM images
                 WHERE deployment = ?1 AND digest = ?2 AND subject <> ?3 AND state = 'available'
                   AND entries IS NOT NULL AND unpacked_bytes IS NOT NULL
                 ORDER BY subject LIMIT 1",
                params![scope.deployment, digest, scope.subject],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
            )
            .optional()?
            .map(|(entries, bytes)| Ok((to_u64(entries)?, to_u64(bytes)?)))
            .transpose()
    }

    /// Whether an `available` record of the deployment, of any subject, names `digest`. Only an
    /// available record names a tree: a `receiving` one has received no tree, and keeps none.
    pub fn image_available_anywhere(
        &self,
        deployment: &str,
        digest: &str,
    ) -> Result<bool, StoreError> {
        let connection = self.connection.lock();
        let count: i64 = connection.query_row(
            "SELECT COUNT(*) FROM images
             WHERE deployment = ?1 AND digest = ?2 AND state = 'available'",
            params![deployment, digest],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }

    /// Completes `images.create`: the record `receiving`, with its upload, is written in the
    /// operation's terminal transaction and is the answer.
    pub fn complete_image_create(
        &self,
        scope: &Scope,
        operation: &str,
        terminal_at: &str,
        record: &ImageRecord,
    ) -> Result<(), StoreError> {
        let image = &record.image;
        let created_ms = image.created_at.timestamp_millis();
        self.complete_with(
            scope,
            operation,
            terminal_at,
            201,
            None,
            Some(&image.digest),
            &success(image)?,
            |transaction| {
                transaction.execute(
                    "INSERT INTO images (deployment, subject, digest, state, size_bytes,
                         received_bytes, entries, unpacked_bytes, upload, created_at, created_at_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                    params![
                        scope.deployment,
                        scope.subject,
                        image.digest,
                        image.state.as_str(),
                        to_i64(image.size_bytes)?,
                        to_i64(image.received_bytes)?,
                        optional_i64(image.entries)?,
                        optional_i64(image.unpacked_bytes)?,
                        record.upload,
                        image.created_at.to_rfc3339(),
                        created_ms,
                    ],
                )?;
                Ok(())
            },
        )
    }

    /// Completes an image operation with the subject's record as it stands, at `status`, and
    /// writes nothing else: a second create of a digest the subject holds, or a complete of an
    /// `available` record.
    pub fn complete_image_record(
        &self,
        scope: &Scope,
        operation: &str,
        terminal_at: &str,
        status: u16,
        image: &Image,
    ) -> Result<(), StoreError> {
        self.complete_with(
            scope,
            operation,
            terminal_at,
            status,
            None,
            Some(&image.digest),
            &success(image)?,
            |_| Ok(()),
        )
    }

    /// Completes `images.chunk`: the record's `received_bytes` moves to `received` with the
    /// answer.
    pub fn complete_image_chunk(
        &self,
        scope: &Scope,
        operation: &str,
        terminal_at: &str,
        digest: &str,
        received: u64,
    ) -> Result<(), StoreError> {
        let result = substrate_wire::ImageChunkResult {
            received_bytes: received,
        };
        self.complete_with(
            scope,
            operation,
            terminal_at,
            200,
            None,
            Some(digest),
            &success(&result)?,
            |transaction| {
                let changed = transaction.execute(
                    "UPDATE images SET received_bytes = ?4
                     WHERE deployment = ?1 AND subject = ?2 AND digest = ?3
                       AND state = 'receiving'",
                    params![scope.deployment, scope.subject, digest, to_i64(received)?],
                )?;
                if changed == 1 {
                    Ok(())
                } else {
                    Err(StoreError::NotAccepted(operation.to_owned()))
                }
            },
        )
    }

    /// Completes `images.complete`: the record becomes `available`, states what the unpack
    /// created and loses its upload, and is the answer, carried by the event `image.created`.
    pub fn complete_image_available(
        &self,
        scope: &Scope,
        operation: &str,
        terminal_at: &str,
        image: &Image,
    ) -> Result<(), StoreError> {
        self.complete_with(
            scope,
            operation,
            terminal_at,
            200,
            None,
            Some(&image.digest),
            &success(image)?,
            |transaction| {
                let changed = transaction.execute(
                    "UPDATE images SET state = 'available', received_bytes = ?4, entries = ?5,
                         unpacked_bytes = ?6, upload = NULL
                     WHERE deployment = ?1 AND subject = ?2 AND digest = ?3",
                    params![
                        scope.deployment,
                        scope.subject,
                        image.digest,
                        to_i64(image.received_bytes)?,
                        optional_i64(image.entries)?,
                        optional_i64(image.unpacked_bytes)?,
                    ],
                )?;
                if changed == 1 {
                    Ok(())
                } else {
                    Err(StoreError::NotAccepted(operation.to_owned()))
                }
            },
        )
    }

    /// Completes an image operation with `error` and removes the subject's record of `digest` in
    /// the same transaction: a digest mismatch, a refused archive or a failed upload leaves
    /// nothing (ADR 0055 decision 3).
    pub fn complete_image_error_removing(
        &self,
        scope: &Scope,
        operation: &str,
        terminal_at: &str,
        status: u16,
        digest: &str,
        error: &ErrorDetail,
    ) -> Result<(), StoreError> {
        self.complete_with(
            scope,
            operation,
            terminal_at,
            status,
            None,
            Some(digest),
            &OperationOutcome::Error {
                error: error.clone(),
            },
            |transaction| {
                transaction.execute(
                    "DELETE FROM images WHERE deployment = ?1 AND subject = ?2 AND digest = ?3",
                    params![scope.deployment, scope.subject, digest],
                )?;
                Ok(())
            },
        )
    }

    /// Completes `images.delete`: the subject's record goes with the answer, carried by the
    /// event `image.deleted`.
    pub fn complete_image_delete(
        &self,
        scope: &Scope,
        operation: &str,
        terminal_at: &str,
        absence: &ImageAbsence,
    ) -> Result<(), StoreError> {
        self.complete_with(
            scope,
            operation,
            terminal_at,
            200,
            None,
            Some(&absence.digest),
            &success(absence)?,
            |transaction| {
                transaction.execute(
                    "DELETE FROM images WHERE deployment = ?1 AND subject = ?2 AND digest = ?3",
                    params![scope.deployment, scope.subject, absence.digest],
                )?;
                Ok(())
            },
        )
    }

    /// Every `receiving` record of the deployment created at or before `created_before`, at most
    /// `limit`: those whose upload outlived the receive bound, or, with `created_before` the
    /// startup instant, those a restart orphaned.
    pub fn stale_receiving_images(
        &self,
        deployment: &str,
        created_before: DateTime<Utc>,
        limit: usize,
    ) -> Result<Vec<StaleImage>, StoreError> {
        let connection = self.connection.lock();
        let mut statement = connection.prepare(
            "SELECT subject, digest, upload FROM images
             WHERE deployment = ?1 AND state = 'receiving' AND created_at_ms <= ?2
             ORDER BY created_at_ms, subject, digest LIMIT ?3",
        )?;
        let limit = i64::try_from(limit).map_err(|_| StoreError::IntegerRange)?;
        statement
            .query_map(
                params![deployment, created_before.timestamp_millis(), limit],
                |row| {
                    Ok(StaleImage {
                        scope: Scope {
                            deployment: deployment.to_owned(),
                            subject: row.get(0)?,
                        },
                        digest: row.get(1)?,
                        upload: row.get(2)?,
                    })
                },
            )?
            .map(|row| row.map_err(StoreError::from))
            .collect()
    }

    /// Removes the subject's `receiving` record of `digest` that names `upload`, outside any
    /// operation: the receive bound passed, or a restart ended its upload. A record that moved on
    /// meanwhile is left as it is.
    pub fn remove_receiving_image(
        &self,
        scope: &Scope,
        digest: &str,
        upload: Option<&str>,
    ) -> Result<bool, StoreError> {
        let mut connection = self.connection.lock();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let removed = transaction.execute(
            "DELETE FROM images WHERE deployment = ?1 AND subject = ?2 AND digest = ?3
               AND state = 'receiving' AND upload IS ?4",
            params![scope.deployment, scope.subject, digest, upload],
        )?;
        transaction.commit()?;
        Ok(removed == 1)
    }
}
