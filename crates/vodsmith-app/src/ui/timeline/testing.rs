//! Shared test builders for the timeline modules.

use vodsmith_core::model::Project;
use vodsmith_core::testutil::{V1, clip, project_with_assets, secs};

/// The test project with `n` back-to-back one-second clips on V1; clip `i`
/// has id `100 + i` and starts at `i` seconds.
pub fn project_with_clips(n: i64) -> Project {
    let mut p = project_with_assets();
    for i in 0..n {
        p.clips.push(clip(100 + i as u64, V1, secs(i), secs(1)));
    }
    p.clips.sort_by_key(|c| (c.track, c.timeline_start, c.id));
    p
}
