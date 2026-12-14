//! What the start screen reads and returns: the series library source and
//! the episode the user asked for. The screen itself is `gallery`.

use std::path::PathBuf;

use vodsmith_core::series::Series;
use vodsmith_media::gallery::{self, LibraryScan};
use vodsmith_media::series::SeriesList;

/// Where the editor reads the series library from. Production reads the
/// user's library; tests give it a temp folder or nothing, so they never
/// look at the real one.
#[derive(Clone, Debug, Default)]
pub enum SeriesStore {
    /// The library from the user's setting (`vodsmith library`).
    #[default]
    UserLibrary,
    /// This library folder.
    #[cfg_attr(not(test), allow(dead_code))]
    Folder(PathBuf),
    /// No series at all.
    #[cfg_attr(not(test), allow(dead_code))]
    Empty,
}

impl SeriesStore {
    /// The series now in the library.
    pub fn list(&self) -> Result<SeriesList, vodsmith_media::MediaError> {
        match self {
            SeriesStore::UserLibrary => SeriesList::load_default(),
            SeriesStore::Folder(p) => SeriesList::load_from(p),
            SeriesStore::Empty => Ok(SeriesList::default()),
        }
    }

    /// The series list, or none when the library cannot be read.
    pub fn series(&self) -> Vec<Series> {
        match self.list() {
            Ok(l) => l.series,
            Err(e) => {
                tracing::warn!("ignoring the unreadable series library: {e}");
                Vec::new()
            }
        }
    }

    /// Every series with its episodes and covers (reads files: run it on a
    /// worker).
    pub fn scan(&self) -> Result<LibraryScan, vodsmith_media::MediaError> {
        Ok(gallery::scan(&self.list()?))
    }
}

/// The episode the user asked for on the start screen.
#[derive(Clone, Debug, PartialEq)]
pub struct EpisodeChoice {
    pub series: String,
    pub episode: u32,
    pub subtitle: String,
}
