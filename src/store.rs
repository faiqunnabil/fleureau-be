//! Everything that is written to or read from SQLite.

use crate::api::{Partner, Plot, Status, SyncRequest, SyncResponse};
use rusqlite::{Connection, OptionalExtension, Result, Transaction, params};
use sha2::{Digest, Sha256};
use std::path::Path;

pub const CODE_SECONDS: i64 = 10 * 60;
pub const POKE_SECONDS: i64 = 30 * 60;
const FORGET_UNPAIRED_SECONDS: i64 = 24 * 60 * 60;
/// Keeps strangers from filling the disk: a couple can store about 2 MB of garden.
const MAX_DEVICES: i64 = 1_000;
/// Letters and digits that are hard to mistake for each other.
const CODE_ALPHABET: &[u8; 32] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";

const SCHEMA: &str = "
CREATE TABLE couple (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    rev INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE TABLE device (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    token_hash BLOB NOT NULL UNIQUE,
    couple_id INTEGER REFERENCES couple(id) ON DELETE SET NULL,
    status TEXT,
    push_token TEXT,
    poked_at INTEGER,
    code TEXT UNIQUE,
    code_expires_at INTEGER,
    seen_at INTEGER NOT NULL
) STRICT;
CREATE INDEX device_couple ON device(couple_id);
CREATE TABLE plot (
    couple_id INTEGER NOT NULL REFERENCES couple(id) ON DELETE CASCADE,
    month TEXT NOT NULL,
    cell INTEGER NOT NULL,
    item TEXT,
    fullness INTEGER NOT NULL,
    planter INTEGER REFERENCES device(id) ON DELETE SET NULL,
    rev INTEGER NOT NULL,
    PRIMARY KEY (couple_id, month, cell)
) STRICT, WITHOUT ROWID;
PRAGMA user_version = 1;
";

#[derive(Clone, Copy, Debug)]
pub struct Device {
    pub id: i64,
    pub couple: Option<i64>,
}

#[derive(Debug, PartialEq)]
pub enum Join {
    Paired,
    AlreadyPaired,
    WrongCode,
}

#[derive(Debug, PartialEq)]
pub enum Poke {
    Sent { push_token: Option<String> },
    TooSoon { wait_seconds: i64 },
    NotPaired,
}

pub struct Store {
    connection: Connection,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        Self::prepare(Connection::open(path)?)
    }

    pub fn in_memory() -> Result<Self> {
        Self::prepare(Connection::open_in_memory()?)
    }

    fn prepare(mut connection: Connection) -> Result<Self> {
        connection.execute_batch(
            "PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON; PRAGMA secure_delete = ON;",
        )?;
        let version: i64 = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if version == 0 {
            let change = connection.transaction()?;
            change.execute_batch(SCHEMA)?;
            change.commit()?;
        }
        Ok(Self { connection })
    }

    pub fn check(&self) -> Result<()> {
        self.connection
            .query_row("SELECT 1 FROM couple LIMIT 1", [], |_| Ok(()))
            .optional()
            .map(|_| ())
    }

    /// Returns false when there is no room for another device.
    pub fn register(&mut self, token: &str, now: i64) -> Result<bool> {
        self.connection.execute(
            "DELETE FROM device WHERE couple_id IS NULL AND seen_at < ?1",
            [now - FORGET_UNPAIRED_SECONDS],
        )?;
        let added = self.connection.execute(
            "INSERT INTO device (token_hash, seen_at)
             SELECT ?1, ?2 WHERE (SELECT count(*) FROM device) < ?3",
            params![hash(token), now, MAX_DEVICES],
        )?;
        Ok(added == 1)
    }

    pub fn authenticate(&mut self, token: &str, now: i64) -> Result<Option<Device>> {
        self.connection
            .query_row(
                "UPDATE device SET seen_at = ?2 WHERE token_hash = ?1 RETURNING id, couple_id",
                params![hash(token), now],
                |row| {
                    Ok(Device {
                        id: row.get(0)?,
                        couple: row.get(1)?,
                    })
                },
            )
            .optional()
    }

    /// Replaces any earlier code of this device. Returns false when it already has a partner.
    pub fn invite(&mut self, device: Device, code: &str, now: i64) -> Result<bool> {
        self.connection.execute(
            "UPDATE device SET code = NULL, code_expires_at = NULL WHERE code_expires_at <= ?1",
            [now],
        )?;
        let changed = self.connection.execute(
            "UPDATE device SET code = ?2, code_expires_at = ?3 WHERE id = ?1 AND couple_id IS NULL",
            params![device.id, code, now + CODE_SECONDS],
        )?;
        Ok(changed == 1)
    }

    pub fn join(&mut self, device: Device, code: &str, now: i64) -> Result<Join> {
        let change = self.connection.transaction()?;
        if couple_of(&change, device.id)?.is_some() {
            return Ok(Join::AlreadyPaired);
        }
        let host: Option<i64> = change
            .query_row(
                "SELECT id FROM device
                 WHERE code = ?1 AND code_expires_at > ?2 AND id <> ?3 AND couple_id IS NULL",
                params![code, now, device.id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(host) = host else {
            return Ok(Join::WrongCode);
        };
        change.execute("INSERT INTO couple DEFAULT VALUES", [])?;
        let couple = change.last_insert_rowid();
        change.execute(
            "UPDATE device SET couple_id = ?1, code = NULL, code_expires_at = NULL, poked_at = NULL
             WHERE id IN (?2, ?3)",
            params![couple, host, device.id],
        )?;
        change.commit()?;
        Ok(Join::Paired)
    }

    /// Forgets the device and everything the couple shared.
    pub fn forget(&mut self, device: Device) -> Result<()> {
        let change = self.connection.transaction()?;
        if let Some(couple) = couple_of(&change, device.id)? {
            change.execute(
                "UPDATE device SET status = NULL, push_token = NULL, poked_at = NULL WHERE couple_id = ?1",
                [couple],
            )?;
            change.execute("DELETE FROM couple WHERE id = ?1", [couple])?;
        }
        change.execute("DELETE FROM device WHERE id = ?1", [device.id])?;
        change.commit()
    }

    /// Stores what the phone sends and returns what it does not know yet. Plots meant for another
    /// couple are ignored, and the answer then holds the whole garden.
    pub fn sync(
        &mut self,
        device: Device,
        request: &SyncRequest,
        now: i64,
    ) -> Result<SyncResponse> {
        let change = self.connection.transaction()?;
        let Some(couple) = couple_of(&change, device.id)? else {
            return Ok(SyncResponse::default());
        };
        change.execute(
            "UPDATE device SET status = ?2, push_token = ?3 WHERE id = ?1",
            params![
                device.id,
                serde_json::to_string(&request.status).map_err(to_sql)?,
                request.push_token
            ],
        )?;
        let (partner, partner_status, poked_at) = partner_of(&change, couple, device.id)?;
        let same_couple = request.couple == Some(couple);
        if same_couple && !request.plots.is_empty() {
            save_plots(&change, couple, device.id, partner, request)?;
        }
        let since = if same_couple { request.since } else { 0 };
        let rev = change.query_row("SELECT rev FROM couple WHERE id = ?1", [couple], |row| {
            row.get(0)
        })?;
        let plots = change
            .prepare_cached(
                "SELECT month, cell, item, fullness, planter IS ?3 FROM plot
                 WHERE couple_id = ?1 AND rev > ?2 ORDER BY month, cell",
            )?
            .query_map(params![couple, since, device.id], |row| {
                Ok(Plot {
                    month: row.get(0)?,
                    cell: row.get(1)?,
                    item: row.get(2)?,
                    fullness: row.get(3)?,
                    mine: row.get(4)?,
                })
            })?
            .collect::<Result<_>>()?;
        let own_poke: Option<i64> = change.query_row(
            "SELECT poked_at FROM device WHERE id = ?1",
            [device.id],
            |row| row.get(0),
        )?;
        change.commit()?;
        Ok(SyncResponse {
            couple: Some(couple),
            rev,
            partner: partner_status.map(|status| Partner { status }),
            plots,
            poked_at,
            poke_wait_seconds: wait(own_poke, now),
        })
    }

    pub fn poke(&mut self, device: Device, now: i64) -> Result<Poke> {
        let change = self.connection.transaction()?;
        let Some(couple) = couple_of(&change, device.id)? else {
            return Ok(Poke::NotPaired);
        };
        let last: Option<i64> = change.query_row(
            "SELECT poked_at FROM device WHERE id = ?1",
            [device.id],
            |row| row.get(0),
        )?;
        let wait_seconds = wait(last, now);
        if wait_seconds > 0 {
            return Ok(Poke::TooSoon { wait_seconds });
        }
        change.execute(
            "UPDATE device SET poked_at = ?2 WHERE id = ?1",
            params![device.id, now],
        )?;
        let push_token = change.query_row(
            "SELECT push_token FROM device WHERE couple_id = ?1 AND id <> ?2",
            params![couple, device.id],
            |row| row.get(0),
        )?;
        change.commit()?;
        Ok(Poke::Sent { push_token })
    }

    pub fn drop_push_token(&mut self, push_token: &str) -> Result<()> {
        self.connection.execute(
            "UPDATE device SET push_token = NULL WHERE push_token = ?1",
            [push_token],
        )?;
        Ok(())
    }
}

fn save_plots(
    change: &Transaction,
    couple: i64,
    device: i64,
    partner: i64,
    request: &SyncRequest,
) -> Result<()> {
    let rev: i64 = change.query_row(
        "UPDATE couple SET rev = rev + 1 WHERE id = ?1 RETURNING rev",
        [couple],
        |row| row.get(0),
    )?;
    let mut save = change.prepare_cached(
        "INSERT INTO plot (couple_id, month, cell, item, fullness, planter, rev)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT DO UPDATE SET
             item = excluded.item, fullness = excluded.fullness,
             planter = excluded.planter, rev = excluded.rev
         WHERE NOT ?8 OR plot.item IS NULL",
    )?;
    for plot in &request.plots {
        let planter = if plot.mine { device } else { partner };
        save.execute(params![
            couple,
            plot.month,
            plot.cell,
            plot.item,
            plot.fullness,
            planter,
            rev,
            request.merge
        ])?;
    }
    Ok(())
}

fn couple_of(connection: &Connection, device: i64) -> Result<Option<i64>> {
    let couple: Option<Option<i64>> = connection
        .query_row(
            "SELECT couple_id FROM device WHERE id = ?1",
            [device],
            |row| row.get(0),
        )
        .optional()?;
    Ok(couple.flatten())
}

fn partner_of(
    connection: &Connection,
    couple: i64,
    device: i64,
) -> Result<(i64, Option<Status>, Option<i64>)> {
    connection.query_row(
        "SELECT id, status, poked_at FROM device WHERE couple_id = ?1 AND id <> ?2",
        params![couple, device],
        |row| {
            let status: Option<String> = row.get(1)?;
            let status = status
                .map(|text| serde_json::from_str(&text).map_err(to_sql))
                .transpose()?;
            Ok((row.get(0)?, status, row.get(2)?))
        },
    )
}

fn wait(last: Option<i64>, now: i64) -> i64 {
    last.map_or(0, |at| (at + POKE_SECONDS - now).clamp(0, POKE_SECONDS))
}

fn to_sql(error: serde_json::Error) -> rusqlite::Error {
    rusqlite::Error::ToSqlConversionFailure(Box::new(error))
}

fn hash(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

pub fn new_token() -> Result<String, getrandom::Error> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

pub fn new_code() -> Result<String, getrandom::Error> {
    let mut bytes = [0u8; 6];
    getrandom::fill(&mut bytes)?;
    Ok(bytes
        .iter()
        .map(|byte| char::from(CODE_ALPHABET[usize::from(byte % 32)]))
        .collect())
}
