//! Analysis cache database and asset keys.
//!
//! Analysis results never go into the project file;
//! they live in `.vodsmith/cache.db`, keyed by [`asset_key`].

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};
use vodsmith_core::io::ProjectPaths;

use crate::error::{MediaError, Result};
use crate::probe::ProbeResult;

const SAMPLE: u64 = 16 * 1024 * 1024;

/// Cache key for a media file (decision Q15): blake3 over the file size, mtime
/// (ns since the Unix epoch) and the first, middle and last 16 MB (the whole
/// file when it is at most 48 MB). Hex, 32 characters (128 bits).
pub fn asset_key(path: &Path) -> Result<String> {
    Ok(file_keys(path)?.0)
}

/// Content key: the Q15 key without the mtime, so a copy of the same
/// bytes has the same key. Same format as [`asset_key`].
pub fn content_key(path: &Path) -> Result<String> {
    Ok(file_keys(path)?.1)
}

/// `(cache_key, content_key)` from one read of the file. Taken once when an
/// asset is added; neither is ever recomputed from a file afterwards.
pub fn file_keys(path: &Path) -> Result<(String, String)> {
    let io = |e| MediaError::io(path, e);
    let mut f = File::open(path).map_err(io)?;
    let meta = f.metadata().map_err(io)?;
    let size = meta.len();
    let mtime_ns: u128 = meta
        .modified()
        .map_err(io)?
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);

    let mut with_mtime = blake3::Hasher::new();
    let mut without = blake3::Hasher::new();
    with_mtime.update(&size.to_le_bytes());
    with_mtime.update(&mtime_ns.to_le_bytes());
    without.update(&size.to_le_bytes());
    let mut buf = vec![0u8; 1024 * 1024];
    let mut hash_range = |f: &mut File, start: u64, len: u64| -> Result<()> {
        f.seek(SeekFrom::Start(start)).map_err(io)?;
        let mut left = len;
        while left > 0 {
            let n = (left as usize).min(buf.len());
            f.read_exact(&mut buf[..n]).map_err(io)?;
            with_mtime.update(&buf[..n]);
            without.update(&buf[..n]);
            left -= n as u64;
        }
        Ok(())
    };
    if size <= 3 * SAMPLE {
        hash_range(&mut f, 0, size)?;
    } else {
        hash_range(&mut f, 0, SAMPLE)?;
        hash_range(&mut f, size / 2 - SAMPLE / 2, SAMPLE)?;
        hash_range(&mut f, size - SAMPLE, SAMPLE)?;
    }
    let hex = |h: blake3::Hasher| h.finalize().to_hex()[..32].to_string();
    Ok((hex(with_mtime), hex(without)))
}

/// Stable short hash of the parameters an artifact was computed with.
pub fn params_hash(parts: &[&str]) -> String {
    let mut h = blake3::Hasher::new();
    for p in parts {
        h.update(&(p.len() as u64).to_le_bytes());
        h.update(p.as_bytes());
    }
    h.finalize().to_hex()[..16].to_string()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ArtifactKind {
    Proxy,
    Waveform,
    Transcript,
    Silence,
    Activity,
    Events,
    DeadAir,
    /// Sound cue hits (dings), per audio stream.
    Sounds,
    /// The transcript of the Game stream: the game's own voice-over, kept
    /// apart from the mic's transcript.
    VoiceOver,
}

impl ArtifactKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ArtifactKind::Proxy => "proxy",
            ArtifactKind::Waveform => "waveform",
            ArtifactKind::Transcript => "transcript",
            ArtifactKind::Silence => "silence",
            ArtifactKind::Activity => "activity",
            ArtifactKind::Events => "events",
            ArtifactKind::DeadAir => "deadair",
            ArtifactKind::Sounds => "sounds",
            ArtifactKind::VoiceOver => "voiceover",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArtifactStatus {
    Ready,
    Failed,
}

impl ArtifactStatus {
    fn as_str(self) -> &'static str {
        match self {
            ArtifactStatus::Ready => "ready",
            ArtifactStatus::Failed => "failed",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Artifact {
    pub key: String,
    pub kind: ArtifactKind,
    pub params_hash: String,
    pub status: ArtifactStatus,
    pub path: Option<PathBuf>,
    pub data: Option<Vec<u8>>,
    /// Seconds since the Unix epoch.
    pub created_at: i64,
}

impl Artifact {
    pub fn ready(
        key: &str,
        kind: ArtifactKind,
        params_hash: &str,
        path: Option<PathBuf>,
        data: Option<Vec<u8>>,
    ) -> Artifact {
        Artifact {
            key: key.to_string(),
            kind,
            params_hash: params_hash.to_string(),
            status: ArtifactStatus::Ready,
            path,
            data,
            created_at: now(),
        }
    }
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

type Migration = fn(&Connection) -> rusqlite::Result<()>;

/// Append only; `user_version` is the number of applied migrations.
const MIGRATIONS: &[Migration] = &[
    |c| {
        c.execute_batch(
            "CREATE TABLE assets (
            key TEXT PRIMARY KEY,
            path TEXT NOT NULL,
            probed_json TEXT NOT NULL,
            created_at INTEGER NOT NULL
         );
         CREATE TABLE artifacts (
            key TEXT NOT NULL,
            kind TEXT NOT NULL CHECK (kind IN
                ('proxy','waveform','transcript','silence','activity','events','deadair')),
            params_hash TEXT NOT NULL,
            status TEXT NOT NULL,
            path TEXT,
            data BLOB,
            created_at INTEGER NOT NULL,
            PRIMARY KEY (key, kind, params_hash)
         );",
        )
    },
    // Sound cue hits (`sounds`): SQLite cannot change a CHECK, so the table is
    // copied into a new one.
    |c| {
        c.execute_batch(
            "CREATE TABLE artifacts_v2 (
            key TEXT NOT NULL,
            kind TEXT NOT NULL CHECK (kind IN
                ('proxy','waveform','transcript','silence','activity','events','deadair','sounds')),
            params_hash TEXT NOT NULL,
            status TEXT NOT NULL,
            path TEXT,
            data BLOB,
            created_at INTEGER NOT NULL,
            PRIMARY KEY (key, kind, params_hash)
         );
         INSERT INTO artifacts_v2 SELECT key, kind, params_hash, status, path, data, created_at
            FROM artifacts;
         DROP TABLE artifacts;
         ALTER TABLE artifacts_v2 RENAME TO artifacts;",
        )
    },
    // The voice-over transcript (`voiceover`), the same way.
    |c| {
        c.execute_batch(
            "CREATE TABLE artifacts_v3 (
            key TEXT NOT NULL,
            kind TEXT NOT NULL CHECK (kind IN
                ('proxy','waveform','transcript','silence','activity','events','deadair','sounds',
                 'voiceover')),
            params_hash TEXT NOT NULL,
            status TEXT NOT NULL,
            path TEXT,
            data BLOB,
            created_at INTEGER NOT NULL,
            PRIMARY KEY (key, kind, params_hash)
         );
         INSERT INTO artifacts_v3 SELECT key, kind, params_hash, status, path, data, created_at
            FROM artifacts;
         DROP TABLE artifacts;
         ALTER TABLE artifacts_v3 RENAME TO artifacts;",
        )
    },
];

/// Handle to `.vodsmith/cache.db`. Cheap to clone; clones share one connection.
#[derive(Clone)]
pub struct CacheDb {
    conn: Arc<Mutex<Connection>>,
}

impl CacheDb {
    /// Opens (creating and migrating) the cache of a project.
    pub fn open(paths: &ProjectPaths) -> Result<CacheDb> {
        Self::open_file(&paths.cache_db())
    }

    pub fn open_file(path: &Path) -> Result<CacheDb> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| MediaError::io(dir, e))?;
        }
        Self::init(Connection::open(path)?)
    }

    pub fn open_in_memory() -> Result<CacheDb> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<CacheDb> {
        // Returns the resulting mode as a row, so query rather than execute.
        conn.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let version = conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))? as usize;
        if version > MIGRATIONS.len() {
            return Err(MediaError::Invalid(format!(
                "cache.db schema version {version} is newer than this build supports"
            )));
        }
        for (i, m) in MIGRATIONS.iter().enumerate().skip(version) {
            let tx = conn.unchecked_transaction()?;
            m(&tx)?;
            tx.pragma_update(None, "user_version", (i + 1) as i64)?;
            tx.commit()?;
        }
        Ok(CacheDb {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn schema_version(&self) -> Result<usize> {
        let v = self
            .conn()
            .query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))?;
        Ok(v as usize)
    }

    pub fn put_asset(&self, key: &str, path: &Path, probe: &ProbeResult) -> Result<()> {
        let json = serde_json::to_string(probe)?;
        self.conn().execute(
            "INSERT OR REPLACE INTO assets (key, path, probed_json, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![key, path.to_string_lossy(), json, now()],
        )?;
        Ok(())
    }

    pub fn get_asset(&self, key: &str) -> Result<Option<ProbeResult>> {
        let json: Option<String> = self
            .conn()
            .query_row(
                "SELECT probed_json FROM assets WHERE key = ?1",
                [key],
                |r| r.get(0),
            )
            .optional()?;
        Ok(json.map(|j| serde_json::from_str(&j)).transpose()?)
    }

    pub fn get_artifact(
        &self,
        key: &str,
        kind: ArtifactKind,
        params_hash: &str,
    ) -> Result<Option<Artifact>> {
        let row = self
            .conn()
            .query_row(
                "SELECT status, path, data, created_at FROM artifacts
                 WHERE key = ?1 AND kind = ?2 AND params_hash = ?3",
                params![key, kind.as_str(), params_hash],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, Option<Vec<u8>>>(2)?,
                        r.get::<_, i64>(3)?,
                    ))
                },
            )
            .optional()?;
        Ok(row.map(|(status, path, data, created_at)| Artifact {
            key: key.to_string(),
            kind,
            params_hash: params_hash.to_string(),
            status: if status == "ready" {
                ArtifactStatus::Ready
            } else {
                ArtifactStatus::Failed
            },
            path: path.map(PathBuf::from),
            data,
            created_at,
        }))
    }

    /// The first `n` bytes of a ready artifact's data (a header), without
    /// reading the rest of the blob. `None` when there is no ready artifact
    /// or it has no data.
    pub fn artifact_head(
        &self,
        key: &str,
        kind: ArtifactKind,
        params_hash: &str,
        n: usize,
    ) -> Result<Option<Vec<u8>>> {
        let row = self
            .conn()
            .query_row(
                "SELECT substr(data, 1, ?4) FROM artifacts
                 WHERE key = ?1 AND kind = ?2 AND params_hash = ?3 AND status = 'ready'",
                params![key, kind.as_str(), params_hash, n as i64],
                |r| r.get::<_, Option<Vec<u8>>>(0),
            )
            .optional()?;
        Ok(row.flatten())
    }

    /// The newest artifact of `kind` for `key` under any parameter set, or
    /// `None`. For readers (the API) that want "whatever was computed".
    pub fn latest_artifact(&self, key: &str, kind: ArtifactKind) -> Result<Option<Artifact>> {
        let row = self
            .conn()
            .query_row(
                "SELECT params_hash, path, data, created_at FROM artifacts
                 WHERE key = ?1 AND kind = ?2 AND status = 'ready'
                 ORDER BY created_at DESC LIMIT 1",
                params![key, kind.as_str()],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, Option<Vec<u8>>>(2)?,
                        r.get::<_, i64>(3)?,
                    ))
                },
            )
            .optional()?;
        Ok(row.map(|(params_hash, path, data, created_at)| Artifact {
            key: key.to_string(),
            kind,
            params_hash,
            status: ArtifactStatus::Ready,
            path: path.map(PathBuf::from),
            data,
            created_at,
        }))
    }

    /// The status of the newest artifact of `kind` for `key` (ready wins over
    /// failed), without loading its data.
    pub fn latest_status(&self, key: &str, kind: ArtifactKind) -> Result<Option<ArtifactStatus>> {
        let status: Option<String> = self
            .conn()
            .query_row(
                "SELECT status FROM artifacts WHERE key = ?1 AND kind = ?2
                 ORDER BY (status = 'ready') DESC, created_at DESC LIMIT 1",
                params![key, kind.as_str()],
                |r| r.get(0),
            )
            .optional()?;
        Ok(status.map(|s| {
            if s == "ready" {
                ArtifactStatus::Ready
            } else {
                ArtifactStatus::Failed
            }
        }))
    }

    /// True when a `Ready` artifact exists (used by the job queue to skip work).
    pub fn has_ready(&self, key: &str, kind: ArtifactKind, params_hash: &str) -> bool {
        matches!(
            self.get_artifact(key, kind, params_hash),
            Ok(Some(a)) if a.status == ArtifactStatus::Ready
        )
    }

    pub fn put_artifact(&self, a: &Artifact) -> Result<()> {
        self.conn().execute(
            "INSERT OR REPLACE INTO artifacts
               (key, kind, params_hash, status, path, data, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                a.key,
                a.kind.as_str(),
                a.params_hash,
                a.status.as_str(),
                a.path.as_ref().map(|p| p.to_string_lossy().into_owned()),
                a.data,
                a.created_at
            ],
        )?;
        Ok(())
    }

    /// Copies what `src` knows about the recording `key` (its probe and every
    /// artifact) into this cache, with each artifact's file path passed
    /// through `rebase` (a proxy moves with its project). Returns how many
    /// artifacts were copied. Used when a short becomes its own project, so
    /// nothing is computed twice.
    pub fn copy_key_from(
        &self,
        src: &CacheDb,
        key: &str,
        rebase: &dyn Fn(&Path) -> PathBuf,
    ) -> Result<usize> {
        type Row = (String, String, String, Option<String>, Option<Vec<u8>>, i64);
        let (asset, rows) = {
            let c = src.conn();
            let asset: Option<(String, String, i64)> = c
                .query_row(
                    "SELECT path, probed_json, created_at FROM assets WHERE key = ?1",
                    [key],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let mut st = c.prepare(
                "SELECT kind, params_hash, status, path, data, created_at FROM artifacts
                 WHERE key = ?1",
            )?;
            let rows = st
                .query_map([key], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<Row>>>()?;
            (asset, rows)
        };
        let c = self.conn();
        if let Some((path, json, at)) = asset {
            c.execute(
                "INSERT OR REPLACE INTO assets (key, path, probed_json, created_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![key, path, json, at],
            )?;
        }
        for (kind, hash, status, path, data, at) in &rows {
            let path = path
                .as_deref()
                .map(|p| rebase(Path::new(p)).to_string_lossy().into_owned());
            c.execute(
                "INSERT OR REPLACE INTO artifacts
                   (key, kind, params_hash, status, path, data, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![key, kind, hash, status, path, data, at],
            )?;
        }
        Ok(rows.len())
    }

    /// Removes every artifact of `kind` for `key` (all parameter sets).
    /// Returns how many rows were removed.
    pub fn invalidate(&self, key: &str, kind: ArtifactKind) -> Result<usize> {
        Ok(self.conn().execute(
            "DELETE FROM artifacts WHERE key = ?1 AND kind = ?2",
            params![key, kind.as_str()],
        )?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write(path: &Path, bytes: &[u8]) {
        let mut f = File::create(path).unwrap();
        f.write_all(bytes).unwrap();
    }

    #[test]
    fn key_stable_and_changes_with_mtime_and_content() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("x.bin");
        write(&p, &[7u8; 1000]);
        let k1 = asset_key(&p).unwrap();
        assert_eq!(k1.len(), 32);
        assert_eq!(k1, asset_key(&p).unwrap());

        let f = File::options().write(true).open(&p).unwrap();
        f.set_modified(SystemTime::now() + std::time::Duration::from_secs(5))
            .unwrap();
        assert_ne!(k1, asset_key(&p).unwrap());

        let p2 = d.path().join("y.bin");
        write(&p2, &[8u8; 1000]);
        assert_ne!(asset_key(&p2).unwrap(), k1);
    }

    #[test]
    fn content_key_ignores_mtime_and_name() {
        let d = tempfile::tempdir().unwrap();
        let a = d.path().join("a.bin");
        let b = d.path().join("copy.bin");
        write(&a, &[7u8; 1000]);
        write(&b, &[7u8; 1000]);
        let f = File::options().write(true).open(&b).unwrap();
        f.set_modified(SystemTime::now() + std::time::Duration::from_secs(60))
            .unwrap();
        assert_eq!(content_key(&a).unwrap(), content_key(&b).unwrap());
        assert_ne!(asset_key(&a).unwrap(), asset_key(&b).unwrap());
        let (cache, content) = file_keys(&a).unwrap();
        assert_eq!(
            (cache.clone(), content.clone()),
            (asset_key(&a).unwrap(), content_key(&a).unwrap())
        );
        assert_ne!(cache, content);
        write(&b, &[8u8; 1000]);
        assert_ne!(content_key(&a).unwrap(), content_key(&b).unwrap());
        write(&b, &[7u8; 1001]);
        assert_ne!(content_key(&a).unwrap(), content_key(&b).unwrap());
    }

    #[test]
    fn key_covers_head_middle_tail_of_large_files() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("big.bin");
        let size = 60 * 1024 * 1024usize;
        let mut data = vec![0u8; size];
        write(&p, &data);
        let t = File::open(&p)
            .unwrap()
            .metadata()
            .unwrap()
            .modified()
            .unwrap();
        let k0 = asset_key(&p).unwrap();
        // Flip a byte in each sampled region (and one outside) keeping mtime.
        let sample = SAMPLE as usize;
        for (pos, expect_change) in [
            (10, true),
            (size / 2, true),
            (size - 10, true),
            (sample + 100, false),
        ] {
            data[pos] = 1;
            write(&p, &data);
            File::options()
                .write(true)
                .open(&p)
                .unwrap()
                .set_modified(t)
                .unwrap();
            assert_eq!(asset_key(&p).unwrap() != k0, expect_change, "pos {pos}");
            data[pos] = 0;
        }
    }

    #[test]
    #[ignore = "needs a real recording: set VODSMITH_REAL_RECORDING"]
    fn key_speed_real_file() {
        let p = crate::real_test_file("VODSMITH_REAL_RECORDING");
        let t = std::time::Instant::now();
        let k = asset_key(&p).unwrap();
        eprintln!("key {k} in {:?}", t.elapsed());
    }

    #[test]
    fn migrate_from_empty_and_reopen() {
        let d = tempfile::tempdir().unwrap();
        let paths = ProjectPaths::new(d.path());
        let db = CacheDb::open(&paths).unwrap();
        assert_eq!(db.schema_version().unwrap(), MIGRATIONS.len());
        drop(db);
        let db = CacheDb::open(&paths).unwrap();
        assert_eq!(db.schema_version().unwrap(), MIGRATIONS.len());
        assert!(paths.cache_db().exists());
    }

    #[test]
    fn a_version_1_cache_keeps_its_artifacts_and_takes_sounds() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("c.db");
        let c = Connection::open(&p).unwrap();
        MIGRATIONS[0](&c).unwrap();
        c.pragma_update(None, "user_version", 1).unwrap();
        c.execute(
            "INSERT INTO artifacts VALUES ('k','silence','h','ready',NULL,x'01',1)",
            [],
        )
        .unwrap();
        drop(c);
        let db = CacheDb::open_file(&p).unwrap();
        assert_eq!(db.schema_version().unwrap(), MIGRATIONS.len());
        let a = db
            .get_artifact("k", ArtifactKind::Silence, "h")
            .unwrap()
            .unwrap();
        assert_eq!(a.data.as_deref(), Some(&[1u8][..]));
        db.put_artifact(&Artifact::ready(
            "k",
            ArtifactKind::Sounds,
            "s",
            None,
            Some(b"[]".to_vec()),
        ))
        .unwrap();
        assert!(
            db.get_artifact("k", ArtifactKind::Sounds, "s")
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn rejects_newer_schema() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("c.db");
        let c = Connection::open(&p).unwrap();
        c.pragma_update(None, "user_version", 99).unwrap();
        drop(c);
        assert!(CacheDb::open_file(&p).is_err());
    }

    #[test]
    fn artifact_put_get_invalidate() {
        let db = CacheDb::open_in_memory().unwrap();
        let ph = params_hash(&["a", "b"]);
        assert_ne!(ph, params_hash(&["ab"]));
        assert!(
            db.get_artifact("k", ArtifactKind::Waveform, &ph)
                .unwrap()
                .is_none()
        );
        let a = Artifact::ready("k", ArtifactKind::Waveform, &ph, None, Some(vec![1, 2, 3]));
        db.put_artifact(&a).unwrap();
        let got = db
            .get_artifact("k", ArtifactKind::Waveform, &ph)
            .unwrap()
            .unwrap();
        assert_eq!(got, a);
        assert!(db.has_ready("k", ArtifactKind::Waveform, &ph));
        // Replace.
        let b = Artifact::ready("k", ArtifactKind::Waveform, &ph, Some("/p".into()), None);
        db.put_artifact(&b).unwrap();
        assert_eq!(
            db.get_artifact("k", ArtifactKind::Waveform, &ph)
                .unwrap()
                .unwrap()
                .path,
            Some(PathBuf::from("/p"))
        );
        db.put_artifact(&Artifact::ready(
            "k",
            ArtifactKind::Waveform,
            "other",
            None,
            None,
        ))
        .unwrap();
        assert_eq!(db.invalidate("k", ArtifactKind::Waveform).unwrap(), 2);
        assert!(!db.has_ready("k", ArtifactKind::Waveform, &ph));
    }

    #[test]
    fn asset_probe_roundtrip() {
        let db = CacheDb::open_in_memory().unwrap();
        let p = ProbeResult {
            container: "c".into(),
            duration: vodsmith_core::time::Ns(5),
            video: None,
            audio: vec![],
            recorded_at: Some("2026-01-01T00:00:00Z".into()),
        };
        db.put_asset("k", Path::new("/a"), &p).unwrap();
        assert_eq!(db.get_asset("k").unwrap(), Some(p));
        assert_eq!(db.get_asset("zz").unwrap(), None);
    }
}
