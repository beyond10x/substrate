//! The subjects' workloads (ADR 0056 decisions 2, 4 and 8): one row per workload in the table
//! `workloads`, and one row per workload in `image_holds`, which a delete removes.
//!
//! The row keeps the deploy's spec, `env` included (W22): a relaunch after a daemon restart needs
//! it. The record a route answers, and every event, is the [`Workload`] without `env`; the ledger
//! holds no input, so no value of `env` reaches it.
//!
//! Every `workload.*` event names as its cause the operation that last put the workload at
//! desired `running` (decision 7), or the stop or delete that moved it.

use std::cell::RefCell;

use rusqlite::{Connection, OptionalExtension as _, TransactionBehavior, params};
use substrate_wire::{
    Event, OperationOutcome, Workload, WorkloadAbsence, WorkloadDeployInput, WorkloadState,
    WorkloadTransition,
};

use crate::events::{append_event, commit_effect};
use crate::{Scope, Store, StoreError, to_u64};

/// One stored workload: its record, its spec with `env`, and the operation events name.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkloadRow {
    pub workload: Workload,
    pub spec: WorkloadDeployInput,
    /// The deploy or start that last put the workload at desired `running`.
    pub cause: String,
    /// The run counter: the number of the last run started, 0 before the first dispatch.
    pub run: u64,
}

/// An event a write appends: its transition, the operation it names and the refusal code of a
/// `workload.failed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkloadEvent<'a> {
    pub transition: &'static str,
    pub operation: &'a str,
    pub refusal: Option<&'a str>,
    /// The state and the restart count the event observes when they are not the record's: a
    /// transition a round caught up, written before the record's own (decision 9: each event
    /// carries the observation of its own transition).
    pub step: Option<WorkloadStep>,
}

/// What a caught-up event observes in place of the record's state and restart count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkloadStep {
    pub state: WorkloadState,
    pub restarts: u64,
}

pub(crate) fn migrate_workloads(connection: &Connection) -> Result<(), StoreError> {
    connection.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS workloads (
            deployment TEXT NOT NULL,
            subject TEXT NOT NULL,
            id TEXT NOT NULL CHECK (length(id) BETWEEN 4 AND 32),
            name TEXT NOT NULL,
            record_json TEXT NOT NULL,
            spec_json TEXT NOT NULL,
            cause TEXT NOT NULL,
            run INTEGER NOT NULL CHECK (run >= 0),
            created_at_ms INTEGER NOT NULL,
            PRIMARY KEY (deployment, subject, id),
            UNIQUE (deployment, subject, name)
        ) WITHOUT ROWID;
        CREATE TABLE IF NOT EXISTS image_holds (
            deployment TEXT NOT NULL,
            subject TEXT NOT NULL,
            holder TEXT NOT NULL,
            digest TEXT NOT NULL CHECK (length(digest) = 71),
            PRIMARY KEY (deployment, subject, holder)
        ) WITHOUT ROWID;
        CREATE INDEX IF NOT EXISTS image_holds_by_digest
            ON image_holds (deployment, subject, digest);
        ",
    )?;
    Ok(())
}

const COLUMNS: &str = "record_json, spec_json, cause, run";

fn read_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<(String, String, String, i64)> {
    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
}

fn into_row(raw: (String, String, String, i64)) -> Result<WorkloadRow, StoreError> {
    Ok(WorkloadRow {
        workload: serde_json::from_str(&raw.0)?,
        spec: serde_json::from_str(&raw.1)?,
        cause: raw.2,
        run: to_u64(raw.3)?,
    })
}

fn load(
    connection: &Connection,
    scope: &Scope,
    id: &str,
) -> Result<Option<WorkloadRow>, StoreError> {
    connection
        .query_row(
            &format!(
                "SELECT {COLUMNS} FROM workloads WHERE deployment = ?1 AND subject = ?2 AND id = ?3"
            ),
            params![scope.deployment, scope.subject, id],
            read_row,
        )
        .optional()?
        .map(into_row)
        .transpose()
}

/// The observation of a `workload.*` event: never `env`, never a log byte.
fn transition(workload: &Workload, event: WorkloadEvent<'_>) -> WorkloadTransition {
    WorkloadTransition {
        workload: workload.id.clone(),
        state: event.step.map_or_else(
            || workload.observed.map(|observed| observed.state),
            |step| Some(step.state),
        ),
        restarts: event.step.map_or(workload.restarts, |step| step.restarts),
        last_exit: workload.last_exit.clone(),
        refusal: event.refusal.map(ToOwned::to_owned),
    }
}

/// Appends `event` for `workload` inside the caller's transaction. An operation the ledger no
/// longer holds leaves the subject itself as the actor, as a host process's events do.
fn append_workload_event(
    connection: &Connection,
    retention: u64,
    scope: &Scope,
    workload: &Workload,
    event: WorkloadEvent<'_>,
    at: &str,
) -> Result<Event, StoreError> {
    let (actor, principal) = connection
        .query_row(
            "SELECT actor, principal FROM operations
             WHERE deployment = ?1 AND subject = ?2 AND operation = ?3",
            params![scope.deployment, scope.subject, event.operation],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
        )
        .optional()?
        .unwrap_or_else(|| (scope.subject.clone(), None));
    append_event(
        connection,
        retention,
        scope,
        &workload.id,
        "workload",
        event.transition,
        at,
        &actor,
        principal.as_deref(),
        event.operation,
        Some(serde_json::to_value(transition(workload, event))?),
    )
}

fn update_record(
    connection: &Connection,
    scope: &Scope,
    workload: &Workload,
    cause: Option<&str>,
    run: Option<u64>,
) -> Result<(), StoreError> {
    let changed = connection.execute(
        "UPDATE workloads
         SET record_json = ?4, cause = COALESCE(?5, cause), run = COALESCE(?6, run)
         WHERE deployment = ?1 AND subject = ?2 AND id = ?3",
        params![
            scope.deployment,
            scope.subject,
            workload.id,
            serde_json::to_string(workload)?,
            cause,
            run.map(crate::to_i64).transpose()?,
        ],
    )?;
    if changed == 1 {
        Ok(())
    } else {
        Err(StoreError::NotAccepted(workload.id.clone()))
    }
}

impl Store {
    /// The subject's workload `id`.
    pub fn workload(&self, scope: &Scope, id: &str) -> Result<Option<WorkloadRow>, StoreError> {
        load(&self.connection.lock(), scope, id)
    }

    /// The id of the subject's workload named `name`.
    pub fn workload_named(&self, scope: &Scope, name: &str) -> Result<Option<String>, StoreError> {
        self.connection
            .lock()
            .query_row(
                "SELECT id FROM workloads WHERE deployment = ?1 AND subject = ?2 AND name = ?3",
                params![scope.deployment, scope.subject, name],
                |row| row.get(0),
            )
            .optional()
            .map_err(StoreError::from)
    }

    /// Every workload of the subject, oldest first.
    pub fn workloads(&self, scope: &Scope) -> Result<Vec<Workload>, StoreError> {
        let connection = self.connection.lock();
        let mut statement = connection.prepare(&format!(
            "SELECT {COLUMNS} FROM workloads WHERE deployment = ?1 AND subject = ?2
             ORDER BY created_at_ms, id"
        ))?;
        statement
            .query_map(params![scope.deployment, scope.subject], read_row)?
            .map(|raw| {
                raw.map_err(StoreError::from)
                    .and_then(into_row)
                    .map(|row| row.workload)
            })
            .collect()
    }

    /// The workloads of the subject and of the deployment, for `workload.limit`.
    pub fn workload_counts(&self, scope: &Scope) -> Result<(u64, u64), StoreError> {
        let (subject, deployment): (i64, i64) = self.connection.lock().query_row(
            "SELECT
                 (SELECT COUNT(*) FROM workloads WHERE deployment = ?1 AND subject = ?2),
                 (SELECT COUNT(*) FROM workloads WHERE deployment = ?1)",
            params![scope.deployment, scope.subject],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        Ok((to_u64(subject)?, to_u64(deployment)?))
    }

    /// Every workload of the deployment with its scope, oldest first: what reconcile and the
    /// supervisor's rounds walk.
    pub fn deployment_workloads(
        &self,
        deployment: &str,
    ) -> Result<Vec<(Scope, WorkloadRow)>, StoreError> {
        let connection = self.connection.lock();
        let mut statement = connection.prepare(&format!(
            "SELECT subject, {COLUMNS} FROM workloads WHERE deployment = ?1
             ORDER BY created_at_ms, id"
        ))?;
        statement
            .query_map(params![deployment], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    (row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?),
                ))
            })?
            .map(|raw| {
                let (subject, raw) = raw?;
                Ok((
                    Scope {
                        deployment: deployment.to_owned(),
                        subject,
                    },
                    into_row(raw)?,
                ))
            })
            .collect()
    }

    /// The holds of the subject's workloads on `digest`: a delete of the image is refused while
    /// one exists.
    pub fn workload_image_holds(&self, scope: &Scope, digest: &str) -> Result<u64, StoreError> {
        let count: i64 = self.connection.lock().query_row(
            "SELECT COUNT(*) FROM image_holds WHERE deployment = ?1 AND subject = ?2 AND digest = ?3",
            params![scope.deployment, scope.subject, digest],
            |row| row.get(0),
        )?;
        to_u64(count)
    }

    /// The image hold of the workload `holder`, if any.
    pub fn image_hold(&self, scope: &Scope, holder: &str) -> Result<Option<String>, StoreError> {
        self.connection
            .lock()
            .query_row(
                "SELECT digest FROM image_holds
                 WHERE deployment = ?1 AND subject = ?2 AND holder = ?3",
                params![scope.deployment, scope.subject, holder],
                |row| row.get(0),
            )
            .optional()
            .map_err(StoreError::from)
    }

    /// Writes a deployed workload and its image hold, durable before the driver is reached
    /// (ADR 0005), with the event `workload.deployed`.
    pub fn insert_workload(
        &self,
        scope: &Scope,
        row: &WorkloadRow,
        at: &str,
    ) -> Result<(), StoreError> {
        let mut connection = self.connection.lock();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute(
            "INSERT INTO workloads (deployment, subject, id, name, record_json, spec_json, cause,
                 run, created_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                scope.deployment,
                scope.subject,
                row.workload.id,
                row.workload.name,
                serde_json::to_string(&row.workload)?,
                serde_json::to_string(&row.spec)?,
                row.cause,
                crate::to_i64(row.run)?,
                row.workload.created_at.timestamp_millis(),
            ],
        )?;
        transaction.execute(
            "INSERT INTO image_holds (deployment, subject, holder, digest) VALUES (?1, ?2, ?3, ?4)",
            params![
                scope.deployment,
                scope.subject,
                row.workload.id,
                row.spec.image.digest
            ],
        )?;
        let event = append_workload_event(
            &transaction,
            self.event_retention,
            scope,
            &row.workload,
            WorkloadEvent {
                transition: "workload.deployed",
                operation: &row.cause,
                refusal: None,
                step: None,
            },
            at,
        )?;
        transaction.commit()?;
        drop(connection);
        self.report_committed(&[commit_effect(scope, &event)]);
        Ok(())
    }

    /// Writes `workload` as the record, with `cause` and `run` where given, and appends `events`
    /// in order, in one transaction.
    pub fn write_workload(
        &self,
        scope: &Scope,
        workload: &Workload,
        cause: Option<&str>,
        run: Option<u64>,
        events: &[WorkloadEvent<'_>],
        at: &str,
    ) -> Result<(), StoreError> {
        let mut connection = self.connection.lock();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        update_record(&transaction, scope, workload, cause, run)?;
        let mut appended = Vec::new();
        for event in events {
            appended.push(append_workload_event(
                &transaction,
                self.event_retention,
                scope,
                workload,
                *event,
                at,
            )?);
        }
        transaction.commit()?;
        drop(connection);
        let effects = appended
            .iter()
            .map(|event| commit_effect(scope, event))
            .collect::<Vec<_>>();
        self.report_committed(&effects);
        Ok(())
    }

    /// Completes a workload operation with `workload` as its success at `status`, writing the
    /// record, `cause` and `run` where given, and `events`, in the operation's terminal
    /// transaction.
    #[allow(clippy::too_many_arguments)] // One terminal transaction and everything it writes.
    pub fn complete_workload(
        &self,
        scope: &Scope,
        operation: &str,
        terminal_at: &str,
        status: u16,
        workload: &Workload,
        cause: Option<&str>,
        run: Option<u64>,
        events: &[WorkloadEvent<'_>],
    ) -> Result<(), StoreError> {
        let appended = RefCell::new(Vec::new());
        let retention = self.event_retention;
        self.complete_with(
            scope,
            operation,
            terminal_at,
            status,
            Some(&workload.id),
            None,
            &OperationOutcome::Success {
                result: serde_json::to_value(workload)?,
            },
            |transaction| {
                update_record(transaction, scope, workload, cause, run)?;
                for event in events {
                    appended.borrow_mut().push(append_workload_event(
                        transaction,
                        retention,
                        scope,
                        workload,
                        *event,
                        terminal_at,
                    )?);
                }
                Ok(())
            },
        )?;
        let effects = appended
            .borrow()
            .iter()
            .map(|event| commit_effect(scope, event))
            .collect::<Vec<_>>();
        self.report_committed(&effects);
        Ok(())
    }

    /// Completes `workloads.delete`: the record and its image hold go with the answer, carried
    /// by the event `workload.deleted`.
    pub fn complete_workload_delete(
        &self,
        scope: &Scope,
        operation: &str,
        terminal_at: &str,
        workload: &Workload,
        absence: &WorkloadAbsence,
    ) -> Result<(), StoreError> {
        let appended = RefCell::new(None);
        let retention = self.event_retention;
        self.complete_with(
            scope,
            operation,
            terminal_at,
            200,
            Some(&workload.id),
            None,
            &OperationOutcome::Success {
                result: serde_json::to_value(absence)?,
            },
            |transaction| {
                transaction.execute(
                    "DELETE FROM workloads WHERE deployment = ?1 AND subject = ?2 AND id = ?3",
                    params![scope.deployment, scope.subject, workload.id],
                )?;
                transaction.execute(
                    "DELETE FROM image_holds
                     WHERE deployment = ?1 AND subject = ?2 AND holder = ?3",
                    params![scope.deployment, scope.subject, workload.id],
                )?;
                *appended.borrow_mut() = Some(append_workload_event(
                    transaction,
                    retention,
                    scope,
                    workload,
                    WorkloadEvent {
                        transition: "workload.deleted",
                        operation,
                        refusal: None,
                        step: None,
                    },
                    terminal_at,
                )?);
                Ok(())
            },
        )?;
        if let Some(event) = appended.borrow().as_ref() {
            self.report_committed(&[commit_effect(scope, event)]);
        }
        Ok(())
    }

    /// Removes a workload whose deploy the driver refused at dispatch, with its image hold, and
    /// closes its events with `workload.deleted` caused by that deploy: the `workload.deployed`
    /// written before dispatch then never names a workload that silently vanished.
    pub fn remove_workload(
        &self,
        scope: &Scope,
        workload: &Workload,
        operation: &str,
        at: &str,
    ) -> Result<(), StoreError> {
        let mut connection = self.connection.lock();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute(
            "DELETE FROM workloads WHERE deployment = ?1 AND subject = ?2 AND id = ?3",
            params![scope.deployment, scope.subject, workload.id],
        )?;
        transaction.execute(
            "DELETE FROM image_holds WHERE deployment = ?1 AND subject = ?2 AND holder = ?3",
            params![scope.deployment, scope.subject, workload.id],
        )?;
        let event = append_workload_event(
            &transaction,
            self.event_retention,
            scope,
            workload,
            WorkloadEvent {
                transition: "workload.deleted",
                operation,
                refusal: None,
                step: None,
            },
            at,
        )?;
        transaction.commit()?;
        drop(connection);
        self.report_committed(&[commit_effect(scope, &event)]);
        Ok(())
    }

    /// The `spec_json` column of a workload, as stored: what holds `env` at rest.
    #[cfg(test)]
    fn workload_spec_json(&self, scope: &Scope, id: &str) -> Option<String> {
        self.connection
            .lock()
            .query_row(
                "SELECT spec_json FROM workloads WHERE deployment = ?1 AND subject = ?2 AND id = ?3",
                params![scope.deployment, scope.subject, id],
                |row| row.get(0),
            )
            .ok()
    }
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use substrate_wire::{
        ImageRef, WorkloadDesired, WorkloadLimits, WorkloadObserved, WorkloadRestart, WorkloadState,
    };

    use super::{WorkloadEvent, WorkloadRow};
    use crate::{Scope, Store};

    fn scope() -> Scope {
        Scope {
            deployment: "dep_1".to_owned(),
            subject: "local:1000".to_owned(),
        }
    }

    pub(crate) fn row(id: &str) -> WorkloadRow {
        let spec = substrate_wire::WorkloadDeployInput {
            name: format!("name-{}", id.to_lowercase().replace('_', "-")),
            image: ImageRef {
                digest: format!("sha256:{}", "a".repeat(64)),
            },
            argv: vec![
                "/bin/probe".to_owned(),
                "say".to_owned(),
                "hello".to_owned(),
            ],
            cwd: None,
            env: [("GREETING".to_owned(), "a-value-kept-at-rest".to_owned())].into(),
            restart: WorkloadRestart::Never,
            limits: WorkloadLimits {
                processes: 16,
                memory_bytes: 67_108_864,
                cpu_millicores: 500,
            },
            labels: substrate_wire::Labels::new(),
            aperture: None,
            apertures: Vec::new(),
            lease_ttl: None,
            user: None,
            stop: None,
        };
        WorkloadRow {
            workload: substrate_wire::Workload {
                id: id.to_owned(),
                name: spec.name.clone(),
                image: spec.image.clone(),
                argv: spec.argv.clone(),
                cwd: "/".to_owned(),
                env_names: spec.env.keys().cloned().collect(),
                restart: spec.restart,
                limits: spec.limits,
                labels: spec.labels.clone(),
                desired: WorkloadDesired::Running,
                observed: Some(WorkloadObserved {
                    state: WorkloadState::Starting,
                    probed_at: Utc::now(),
                }),
                restarts: 0,
                last_exit: None,
                applied: None,
                created_at: Utc::now(),
                lease_ttl: None,
                lease_expires_at: None,
            },
            spec,
            cause: "op_deploy".to_owned(),
            run: 0,
        }
    }

    #[test]
    fn a_workload_env_is_kept_in_the_workloads_table() {
        let store = Store::open(":memory:").expect("open store");
        let row = row("wl_1");
        store
            .insert_workload(&scope(), &row, &Utc::now().to_rfc3339())
            .expect("insert");
        let stored = store.workload_spec_json(&scope(), "wl_1").expect("a row");
        assert!(stored.contains("a-value-kept-at-rest"), "{stored}");
        let read = store
            .workload(&scope(), "wl_1")
            .expect("read")
            .expect("row");
        assert_eq!(read.spec.env, row.spec.env);
        // The record a route answers names `env`'s names and never a value.
        let record = serde_json::to_string(&read.workload).expect("serializes");
        assert!(!record.contains("a-value-kept-at-rest"), "{record}");
        assert_eq!(read.workload.env_names, ["GREETING"]);
    }

    #[test]
    fn a_workload_holds_its_image_until_it_is_removed() {
        let store = Store::open(":memory:").expect("open store");
        let row = row("wl_1");
        store
            .insert_workload(&scope(), &row, &Utc::now().to_rfc3339())
            .expect("insert");
        assert_eq!(
            store
                .workload_image_holds(&scope(), &row.spec.image.digest)
                .expect("holds"),
            1
        );
        assert_eq!(store.workload_counts(&scope()).expect("counts"), (1, 1));
        assert_eq!(
            store
                .workload_named(&scope(), &row.workload.name)
                .expect("named"),
            Some("wl_1".to_owned())
        );
        store
            .remove_workload(
                &scope(),
                &row.workload,
                "op_delete",
                &Utc::now().to_rfc3339(),
            )
            .expect("remove");
        assert_eq!(
            store
                .workload_image_holds(&scope(), &row.spec.image.digest)
                .expect("holds"),
            0
        );
        assert!(store.workload(&scope(), "wl_1").expect("read").is_none());
    }

    #[test]
    fn a_write_appends_its_events_in_order_with_the_transition_observation() {
        let store = Store::open(":memory:").expect("open store");
        let mut row = row("wl_1");
        store
            .insert_workload(&scope(), &row, &Utc::now().to_rfc3339())
            .expect("insert");
        row.workload.observed = Some(WorkloadObserved {
            state: WorkloadState::Running,
            probed_at: Utc::now(),
        });
        store
            .write_workload(
                &scope(),
                &row.workload,
                None,
                Some(1),
                &[WorkloadEvent {
                    transition: "workload.running",
                    operation: "op_deploy",
                    refusal: None,
                    step: None,
                }],
                &Utc::now().to_rfc3339(),
            )
            .expect("write");
        let page = store
            .events(&scope(), None, 100)
            .expect("events")
            .expect("a page");
        let transitions = page
            .items
            .iter()
            .filter(|event| event.resource_kind == "workload")
            .map(|event| event.transition.as_str())
            .collect::<Vec<_>>();
        assert_eq!(transitions, ["workload.deployed", "workload.running"]);
        for event in page
            .items
            .iter()
            .filter(|event| event.resource_kind == "workload")
        {
            assert_eq!(event.validate_closed_shape(), Ok(()));
            assert!(
                !event
                    .observation
                    .to_string()
                    .contains("a-value-kept-at-rest")
            );
        }
        assert_eq!(
            store
                .workload(&scope(), "wl_1")
                .expect("read")
                .expect("row")
                .run,
            1
        );
    }
}
