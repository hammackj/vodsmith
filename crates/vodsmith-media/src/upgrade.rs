//! Upgrading old MJPEG proxies to H.264.
//!
//! Episodes made by older versions keep an all-intra `video.mov` proxy of about
//! 25 GB per hour. [`scan`] finds them (sizes measured from disk), splitting
//! off the recordings whose original is gone: those cannot be rebuilt and
//! their old proxy, the only playable copy, is kept. [`queue_rebuild`] queues
//! the same `rebuild` proxy jobs `vodsmith proxies --rebuild` makes; the old
//! file is removed by the job itself once the new one is in place
//! ([`crate::proxy::retire_replaced_video`]).

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use vodsmith_core::io::{ProjectPaths, find_video_proxy};
use vodsmith_core::model::{Asset, AssetId, Project, ProxyCodec};
use vodsmith_core::time::Ns;

use crate::cache::CacheDb;
use crate::jobs::{JobId, JobKind, JobQueue};
use crate::proxy::{ProxyJob, is_mjpeg_proxy, proxy_dir};

/// Bitrate the new H.264 proxy is estimated at (decision 0003: 4 to 6 Mbit/s
/// on gameplay, 4.5 as the working figure).
pub const ESTIMATE_BITS_PER_SECOND: i128 = 4_500_000;

/// One recording with a legacy MJPEG proxy.
#[derive(Clone, Debug, PartialEq)]
pub struct LegacyProxy {
    pub asset: AssetId,
    /// The recording's cache key (its proxy directory name).
    pub key: String,
    /// The original's file name (what the notice names).
    pub name: String,
    /// The `video.mov` on disk.
    pub file: PathBuf,
    /// Its size, measured from disk.
    pub bytes: u64,
    /// Estimated size of the H.264 replacement.
    pub estimated_bytes: u64,
}

/// What [`scan`] found.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UpgradeScan {
    /// Legacy proxies whose original exists: can be rebuilt.
    pub upgradable: Vec<LegacyProxy>,
    /// Legacy proxies whose original is missing: skipped, old proxy kept.
    pub offline: Vec<LegacyProxy>,
}

impl UpgradeScan {
    pub fn is_empty(&self) -> bool {
        self.upgradable.is_empty()
    }
    /// Disk used by the proxies that would be rebuilt.
    pub fn old_bytes(&self) -> u64 {
        self.upgradable.iter().map(|p| p.bytes).sum()
    }
    /// Estimated disk the replacements use.
    pub fn new_bytes(&self) -> u64 {
        self.upgradable.iter().map(|p| p.estimated_bytes).sum()
    }
    /// File names of the offline recordings left alone.
    pub fn offline_names(&self) -> Vec<String> {
        self.offline.iter().map(|p| p.name.clone()).collect()
    }
}

/// Estimated H.264 proxy size for `duration` of video at 4.5 Mbit/s.
pub fn estimate_new_bytes(duration: Ns) -> u64 {
    let ns = i128::from(duration.0.max(0));
    (ns * ESTIMATE_BITS_PER_SECOND / 8 / 1_000_000_000) as u64
}

/// Stat-only: the legacy MJPEG proxies of `project`'s recordings. A proxy
/// counts as legacy when `video.mov` is the one the resolver picks (no
/// `video.mp4` beside it). Empty when the project builds MJPEG on purpose.
pub fn scan(project: &Project, paths: &ProjectPaths) -> UpgradeScan {
    let mut out = UpgradeScan::default();
    if project.settings.proxy_codec != ProxyCodec::H264 {
        return out;
    }
    for a in &project.assets {
        let Some(file) = find_video_proxy(&proxy_dir(paths, &a.cache_key)) else {
            continue;
        };
        if !is_mjpeg_proxy(&file) {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&file) else {
            continue;
        };
        let legacy = LegacyProxy {
            asset: a.id,
            key: a.cache_key.clone(),
            name: a.path.file_name().map_or_else(
                || a.path.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            ),
            file,
            bytes: meta.len(),
            estimated_bytes: estimate_new_bytes(a.duration),
        };
        if a.path.is_file() {
            out.upgradable.push(legacy);
        } else {
            out.offline.push(legacy);
        }
    }
    out
}

/// Bytes of `before`'s upgradable proxies whose `video.mov` is gone now.
pub fn freed_since(before: &UpgradeScan) -> u64 {
    before
        .upgradable
        .iter()
        .filter(|p| !p.file.exists())
        .map(|p| p.bytes)
        .sum()
}

/// Queues one video proxy job (`rebuild`) per upgradable recording of `scan`
/// that has none queued or running. Returns the new jobs' ids. Preview keeps
/// the old proxy until a job replaces it.
pub fn queue_rebuild(
    queue: &JobQueue,
    db: &CacheDb,
    paths: &ProjectPaths,
    project: &Project,
    scan: &UpgradeScan,
) -> Vec<JobId> {
    let busy: Vec<String> = queue
        .statuses()
        .into_iter()
        .filter(|s| s.kind == JobKind::Proxy && !s.state.is_finished())
        .map(|s| s.asset)
        .collect();
    scan.upgradable
        .iter()
        .filter_map(|l| project.asset(l.asset))
        .filter(|a| a.path.is_file() && !busy.contains(&a.cache_key))
        .map(|a| queue.submit(rebuild_job(a, db, paths)))
        .collect()
}

fn rebuild_job(a: &Asset, db: &CacheDb, paths: &ProjectPaths) -> ProxyJob {
    ProxyJob {
        src: a.path.clone(),
        key: a.cache_key.clone(),
        paths: paths.clone(),
        db: db.clone(),
        source_size: a.video.as_ref().map(|v| (v.width, v.height)),
        codec: ProxyCodec::H264,
        rebuild: true,
    }
}

/// `24.6 GB`, `850 MB` (decimal units, one decimal for GB).
pub fn format_bytes(bytes: u64) -> String {
    const GB: f64 = 1e9;
    const MB: f64 = 1e6;
    let b = bytes as f64;
    if b >= GB / 10.0 {
        format!("{:.1} GB", b / GB)
    } else {
        format!("{:.0} MB", b / MB)
    }
}

/// The notice text: `N old proxies use 24.6 GB. Rebuild them smaller (about
/// 2.0 GB)?`
pub fn notice_text(scan: &UpgradeScan) -> String {
    let n = scan.upgradable.len();
    format!(
        "{n} old prox{} use{} {}. Rebuild {} smaller (about {})?",
        if n == 1 { "y" } else { "ies" },
        if n == 1 { "s" } else { "" },
        format_bytes(scan.old_bytes()),
        if n == 1 { "it" } else { "them" },
        format_bytes(scan.new_bytes()),
    )
}

/// Editor state kept with the episode but outside the project file
/// (`.vodsmith/ui-state.json`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiState {
    /// "Not now" was pressed on the old-proxy notice.
    pub proxy_upgrade_dismissed: bool,
    /// Timeline lane heights the user dragged, in px, keyed by
    /// track id. Only heights that differ from the default are kept.
    pub track_heights: BTreeMap<u64, f32>,
    /// The game log lane's height, when it is not the default.
    pub game_log_height: Option<f32>,
    /// Timeline zoom (nanoseconds per pixel) and scroll position.
    pub zoom_ns_per_px: Option<f64>,
    pub scroll_ns: Option<i64>,
}

impl UiState {
    /// Missing or unreadable state is the default (nothing dismissed).
    pub fn load(paths: &ProjectPaths) -> UiState {
        std::fs::read(paths.ui_state_file())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    /// Atomic (see [`crate::library::write_atomic`]).
    pub fn save(&self, paths: &ProjectPaths) -> std::io::Result<()> {
        let bytes = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        crate::library::write_atomic(&paths.ui_state_file(), &bytes).map_err(std::io::Error::other)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use vodsmith_core::model::Project;

    fn asset(id: u64, path: &Path, key: &str, secs: i64) -> Asset {
        let mut a = vodsmith_core::testutil::project_with_assets().assets[0].clone();
        a.id = AssetId(id);
        a.path = path.to_owned();
        a.cache_key = key.into();
        a.duration = Ns(secs * 1_000_000_000);
        a
    }

    fn write(path: &Path, bytes: usize) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, vec![0u8; bytes]).unwrap();
    }

    fn fixture() -> (tempfile::TempDir, ProjectPaths, Project) {
        let tmp = tempfile::tempdir().unwrap();
        let paths = ProjectPaths::new(tmp.path().join("ep"));
        let online = tmp.path().join("online.mkv");
        std::fs::write(&online, b"x").unwrap();
        let mut p = vodsmith_core::testutil::project_with_assets();
        p.assets.clear();
        p.assets.push(asset(1, &online, "aaaa", 3600));
        p.assets
            .push(asset(2, &tmp.path().join("gone.mkv"), "bbbb", 1800));
        p.assets.push(asset(3, &online, "cccc", 60));
        write(&proxy_dir(&paths, "aaaa").join("video.mov"), 1000);
        write(&proxy_dir(&paths, "bbbb").join("video.mov"), 500);
        // Already H.264.
        write(&proxy_dir(&paths, "cccc").join("video.mp4"), 10);
        (tmp, paths, p)
    }

    #[test]
    fn estimate_is_duration_at_4_5_mbit() {
        // One hour: 3600 * 4.5e6 / 8 = 2.025 GB.
        assert_eq!(estimate_new_bytes(Ns(3600 * 1_000_000_000)), 2_025_000_000);
        assert_eq!(estimate_new_bytes(Ns(-5)), 0);
    }

    #[test]
    fn scan_measures_old_proxies_and_splits_off_offline_ones() {
        let (_t, paths, p) = fixture();
        let s = scan(&p, &paths);
        assert_eq!(s.upgradable.len(), 1);
        assert_eq!(s.upgradable[0].bytes, 1000);
        assert_eq!(s.old_bytes(), 1000);
        assert_eq!(s.new_bytes(), 2_025_000_000);
        assert_eq!(s.offline_names(), vec!["gone.mkv".to_string()]);
    }

    #[test]
    fn scan_ignores_h264_proxies_and_projects_that_build_mjpeg() {
        let (_t, paths, mut p) = fixture();
        std::fs::write(proxy_dir(&paths, "aaaa").join("video.mp4"), b"y").unwrap();
        assert!(scan(&p, &paths).is_empty(), "video.mp4 wins over video.mov");
        std::fs::remove_file(proxy_dir(&paths, "aaaa").join("video.mp4")).unwrap();
        assert!(!scan(&p, &paths).is_empty());
        p.settings.proxy_codec = ProxyCodec::Mjpeg;
        assert!(scan(&p, &paths).is_empty());
    }

    #[test]
    fn notice_text_names_sizes() {
        let s = UpgradeScan {
            upgradable: vec![LegacyProxy {
                asset: AssetId(1),
                key: "k".into(),
                name: "a.mkv".into(),
                file: "x".into(),
                bytes: 24_600_000_000,
                estimated_bytes: 2_000_000_000,
            }],
            offline: Vec::new(),
        };
        assert_eq!(
            notice_text(&s),
            "1 old proxy uses 24.6 GB. Rebuild it smaller (about 2.0 GB)?"
        );
    }

    #[test]
    fn retire_keeps_the_old_proxy_until_the_new_one_is_in_place() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        write(&dir.join("video.mov"), 100);
        // No new file, or an empty one: nothing is removed.
        assert_eq!(
            crate::proxy::retire_replaced_video(dir, ProxyCodec::H264).unwrap(),
            0
        );
        write(&dir.join("video.mp4"), 0);
        assert_eq!(
            crate::proxy::retire_replaced_video(dir, ProxyCodec::H264).unwrap(),
            0
        );
        assert!(dir.join("video.mov").is_file());
        write(&dir.join("video.mp4"), 10);
        assert_eq!(
            crate::proxy::retire_replaced_video(dir, ProxyCodec::H264).unwrap(),
            100
        );
        assert!(!dir.join("video.mov").exists() && dir.join("video.mp4").is_file());
    }

    #[test]
    fn freed_counts_only_deleted_files() {
        let (_t, paths, p) = fixture();
        let s = scan(&p, &paths);
        assert_eq!(freed_since(&s), 0);
        std::fs::remove_file(&s.upgradable[0].file).unwrap();
        assert_eq!(freed_since(&s), 1000);
    }

    #[test]
    fn ui_state_round_trips_and_defaults() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = ProjectPaths::new(tmp.path());
        assert!(!UiState::load(&paths).proxy_upgrade_dismissed);
        UiState {
            proxy_upgrade_dismissed: true,
            ..UiState::default()
        }
        .save(&paths)
        .unwrap();
        assert!(UiState::load(&paths).proxy_upgrade_dismissed);
        std::fs::write(paths.ui_state_file(), b"junk").unwrap();
        assert!(!UiState::load(&paths).proxy_upgrade_dismissed);
    }

    #[test]
    fn ui_state_keeps_track_heights() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = ProjectPaths::new(tmp.path());
        let state = UiState {
            proxy_upgrade_dismissed: true,
            track_heights: BTreeMap::from([(3, 120.0), (7, 24.0)]),
            game_log_height: Some(48.0),
            zoom_ns_per_px: Some(2_500_000.5),
            scroll_ns: Some(42_000_000_000),
        };
        state.save(&paths).unwrap();
        assert_eq!(UiState::load(&paths), state);
        let json = std::fs::read_to_string(paths.ui_state_file()).unwrap();
        assert!(json.contains("\"track_heights\""), "{json}");
        // An older file without track heights still loads.
        std::fs::write(
            paths.ui_state_file(),
            br#"{"proxy_upgrade_dismissed": true}"#,
        )
        .unwrap();
        let old = UiState::load(&paths);
        assert!(old.proxy_upgrade_dismissed && old.track_heights.is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn offline_recordings_are_never_queued_and_keep_their_proxy() {
        let (tmp, paths, p) = fixture();
        let db = CacheDb::open(&paths).unwrap();
        let q = JobQueue::new(tokio::runtime::Handle::current(), Some(db.clone()));
        q.set_paused(true);
        let s = scan(&p, &paths);
        let ids = queue_rebuild(&q, &db, &paths, &p, &s);
        assert_eq!(ids.len(), 1, "only the online recording");
        let queued: Vec<String> = q.statuses().into_iter().map(|s| s.asset).collect();
        assert_eq!(queued, vec!["aaaa".to_string()]);
        for id in ids {
            q.cancel(id);
        }
        // Even asked directly, the offline proxy is not touched by a retire.
        let off = &s.offline[0];
        assert!(off.file.is_file());
        // A job for it could not run (no original), so nothing replaces it.
        assert!(!proxy_dir(&paths, "bbbb").join("video.mp4").exists());
        drop(tmp);
    }
}
