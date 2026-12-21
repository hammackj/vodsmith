//! File > YouTube uploads…: the library's rendered videos and their upload
//! to YouTube (see `vodsmith_api::youtube`), with today's quota; and the
//! published ones: linking projects to the channel's videos (uploaded in
//! Studio, say), their views, and sending a changed title, description,
//! tags or thumbnail to YouTube.
//!
//! Everything that touches the disk or the network runs on a worker: the
//! list (it loads every rendered project to plan its upload), the sign-in,
//! the uploads (one at a time, the others waiting their turn), finding and
//! saving links, reading the videos again and updates.
//!
//! An upload today's quota cannot take is held, not failed: it is saved in
//! `youtube-held.json` and starts by itself once the quota has reset, also
//! after the editor was closed and opened again.
//!
//! With several channels each video goes to its own channel (its choice,
//! its series', else the default), with that channel's sign-in and its
//! client's quota; the top of the window lists the channels.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use egui::{Context, Id, RichText, vec2};
use vodsmith_api::youtube::channel::{self as ytchannel, Changes, Proposal, Pushed};
use vodsmith_api::youtube::held::{self, Held};
use vodsmith_api::youtube::upload::{self, Plan, UploadOptions, UploadState, Uploaded, Uploader};
use vodsmith_api::youtube::{
    self as yt, ChannelOverview, Endpoints, Files, Overview, channels, oauth,
};
use vodsmith_core::time::unix_secs_i64 as now;
use vodsmith_media::series::SeriesList;

use super::{theme, widgets};

/// One rendered video of the library.
#[derive(Clone, Debug)]
pub struct Row {
    pub dir: PathBuf,
    pub label: String,
    pub plan: Result<Plan, String>,
    pub state: UploadState,
    /// For a linked video: what differs from YouTube's last snapshot.
    pub changes: Option<Changes>,
    /// The channel it chose (or its series did); `None` is the default.
    pub channel: Option<String>,
}

struct Running {
    dir: PathBuf,
    label: String,
    unscheduled: bool,
    sent: Arc<AtomicU64>,
    total: Arc<AtomicU64>,
    cancel: Arc<AtomicBool>,
    /// The error, whether it was the quota (then it is held), and whether
    /// the saved session cannot finish it (then it can start over).
    rx: Receiver<Result<Uploaded, (String, bool, bool)>>,
}

pub struct YoutubeUi {
    window: bool,
    /// Test overrides of the config files and the library.
    files: Option<Files>,
    library: Option<PathBuf>,
    pub endpoints: Endpoints,
    overview: Option<Overview>,
    rows: Vec<Row>,
    listing: Option<Receiver<Vec<Row>>>,
    listed: Option<Instant>,
    running: Option<Running>,
    waiting: Vec<PathBuf>,
    /// Waiting uploads that did not start from the window's rows: the
    /// render queue's ("Upload when done") and held ones let go after the
    /// reset, with their labels and whether they go up without a publish
    /// time (the render queue's always do).
    after_render: Vec<(PathBuf, String, bool)>,
    /// Uploads waiting for the quota to reset, as saved in
    /// `youtube-held.json` (read once the config folder is known).
    held: Vec<Held>,
    held_loaded: bool,
    /// The sign-in: its address once known, then the channel or the error.
    login_url: Option<String>,
    login: Option<Receiver<LoginMsg>>,
    /// Start the browser for the sign-in (off in the UI tests).
    pub spawn_programs: bool,
    pub launched: Vec<String>,
    errors: Vec<(PathBuf, String)>,
    /// Uploads whose saved session was started with other settings: they
    /// offer "Start over" (a new session).
    restartable: Vec<PathBuf>,
    /// The upload to start next with a new session ("Start over").
    start_over: Option<PathBuf>,
    /// The channel name was looked up again since the window opened (a
    /// sign-in whose lookup failed).
    channel_tried: bool,
    /// "Link published videos…": the matches being found, then shown with
    /// a tick each, then being saved.
    finding: Option<Receiver<Result<Vec<Proposal>, String>>>,
    proposals: Option<Vec<(Proposal, bool)>>,
    linking: Option<Receiver<Result<usize, String>>>,
    /// Reading the linked videos again (once each time the window opens,
    /// and on "Refresh").
    refreshing: Option<Receiver<Result<usize, String>>>,
    refreshed: bool,
    /// The row whose "Update on YouTube…" is open, and its thumbnail tick.
    confirm: Option<(PathBuf, bool)>,
    pushing: Option<(PathBuf, Receiver<Result<Pushed, String>>)>,
    /// The channel whose "Remove" waits for its confirmation.
    confirm_remove: Option<String>,
}

enum LoginMsg {
    Url(String),
    Done(Result<String, String>),
}

impl Default for YoutubeUi {
    fn default() -> Self {
        YoutubeUi {
            window: false,
            files: None,
            library: None,
            endpoints: Endpoints::default(),
            overview: None,
            rows: Vec::new(),
            listing: None,
            listed: None,
            running: None,
            waiting: Vec::new(),
            after_render: Vec::new(),
            held: Vec::new(),
            held_loaded: false,
            login_url: None,
            login: None,
            spawn_programs: !cfg!(test),
            launched: Vec::new(),
            errors: Vec::new(),
            restartable: Vec::new(),
            start_over: None,
            channel_tried: false,
            finding: None,
            proposals: None,
            linking: None,
            refreshing: None,
            refreshed: false,
            confirm: None,
            pushing: None,
            confirm_remove: None,
        }
    }
}

/// Comments on the project's Nox card, when it has one, and has the card
/// brought up to date (its YouTube line).
fn nox_comment(dir: &std::path::Path, text: &str) {
    if let Err(e) = vodsmith_api::hooks::comment(dir, text) {
        tracing::warn!("Nox comment: {e}");
    }
    vodsmith_api::hooks::refresh(dir);
}

/// What the app should show.
#[derive(Default)]
pub struct YoutubeOut {
    pub toasts: Vec<(String, bool)>,
}

/// Every rendered or linked video of the library, planned.
fn list(library: Option<PathBuf>) -> Vec<Row> {
    let list = match &library {
        Some(root) => SeriesList::load_from(root),
        None => SeriesList::load_default(),
    };
    let Ok(list) = list else { return Vec::new() };
    let mut dirs: Vec<PathBuf> = Vec::new();
    for s in &list.series {
        let mut eps = list.episode_numbers(&s.id);
        eps.sort_by_key(|(_, n)| *n);
        dirs.extend(eps.into_iter().map(|(d, _)| d));
    }
    if let Some(root) = list.root()
        && let Ok(v) = vodsmith_media::videos::VideoList::load_from(root)
    {
        dirs.extend(v.videos.iter().map(|x| v.dir_of(&x.id)));
    }
    dirs.into_iter()
        .filter(|d| {
            upload::rendered_video(d).is_some_and(|v| v.is_file())
                || upload::load_state(d).video_id.is_some()
        })
        .filter_map(|dir| {
            let project =
                vodsmith_core::io::load(&vodsmith_core::io::ProjectPaths::new(&dir)).ok()?;
            let label = if project.metadata.title.trim().is_empty() {
                dir.display().to_string()
            } else {
                project.metadata.title.clone()
            };
            let state = upload::load_state(&dir);
            Some(Row {
                plan: upload::plan(&dir, &project, &UploadOptions::default())
                    .map_err(|e| e.to_string()),
                channel: vodsmith_media::library::youtube_channel_for(&dir, &project.metadata),
                changes: state
                    .video_id
                    .as_ref()
                    .and_then(|_| ytchannel::changes(&dir, &project).ok()),
                state,
                label,
                dir,
            })
        })
        .collect()
}

/// The files of every channel that is signed in (the one-channel layout's
/// sign-in when there is no list).
fn connected_channels(base: &Files) -> Vec<Files> {
    let reg = channels::Registry::load(&base.config);
    if reg.channels.is_empty() {
        let legacy = Files::in_dir(&base.config);
        let f = if base.token.exists() {
            base.clone()
        } else {
            legacy
        };
        return if f.token.exists() {
            vec![f]
        } else {
            Vec::new()
        };
    }
    reg.channels
        .iter()
        .map(|c| channels::files_of(&base.config, c))
        .filter(|f| f.token.exists())
        .collect()
}

/// The channel of the overview a row with `channel` uploads to: that one,
/// else the default.
fn channel_of<'a>(ov: &'a Overview, channel: Option<&str>) -> Option<&'a ChannelOverview> {
    match channel {
        Some(id) => ov.channels.iter().find(|c| c.id == id),
        None => ov.channels.iter().find(|c| c.default),
    }
}

fn gb(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / 1e9)
}

impl YoutubeUi {
    #[cfg(test)]
    pub fn use_for_test(&mut self, files: Files, library: PathBuf) {
        self.files = Some(files);
        self.library = Some(library);
        self.listed = None;
    }

    #[cfg(test)]
    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    fn files(&self) -> Option<Files> {
        self.files.clone().or_else(Files::default_files)
    }

    pub fn open_window(&mut self) {
        self.window = true;
        self.listed = None;
        self.channel_tried = false;
        self.refreshed = false;
    }

    /// Finds the channel's videos that match projects not linked yet.
    fn find_links(&mut self) {
        let Some(files) = self.files() else { return };
        let (tx, rx) = channel();
        let (ep, library) = (self.endpoints.clone(), self.library.clone());
        std::thread::spawn(move || {
            let r = (|| -> Result<Vec<Proposal>, String> {
                let all = ytchannel::candidates(library.as_deref());
                let mut out = Vec::new();
                // Each channel's videos against the projects that upload to it.
                for f in connected_channels(&files) {
                    let up = Uploader::new(&f, ep.clone()).map_err(|e| e.to_string())?;
                    let videos = up.uploads().map_err(|e| e.to_string())?;
                    let cands: Vec<_> = all
                        .iter()
                        .filter(|c| {
                            files
                                .for_project(&c.dir)
                                .is_ok_and(|p| p.channel == f.channel)
                        })
                        .cloned()
                        .collect();
                    out.extend(ytchannel::propose(&cands, &videos));
                }
                Ok(out)
            })();
            let _ = tx.send(r);
        });
        self.finding = Some(rx);
        self.proposals = None;
    }

    fn save_links(&mut self, chosen: Vec<Proposal>) {
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let r = (|| -> Result<usize, String> {
                for p in &chosen {
                    ytchannel::link(&p.dir, &p.video, false).map_err(|e| e.to_string())?;
                    nox_comment(
                        &p.dir,
                        &format!("**Linked** {} ({})", p.video.url(), p.video.privacy),
                    );
                }
                Ok(chosen.len())
            })();
            let _ = tx.send(r);
        });
        self.linking = Some(rx);
    }

    /// Reads the linked videos again (views, title...).
    fn refresh_linked(&mut self) {
        let dirs: Vec<PathBuf> = self
            .rows
            .iter()
            .filter(|r| r.state.video_id.is_some())
            .map(|r| r.dir.clone())
            .collect();
        self.refresh_stats(dirs, false);
    }

    /// Reads the linked videos of `dirs` from YouTube again for the
    /// library's stats, unless a reading is under way. `quiet`:
    /// a failure is only logged. False when there is no sign-in to use.
    pub fn refresh_stats(&mut self, dirs: Vec<PathBuf>, quiet: bool) -> bool {
        let Some(files) = self.files() else {
            return false;
        };
        if connected_channels(&files).is_empty() {
            return false;
        }
        if self.refreshing.is_some() || dirs.is_empty() {
            return true;
        }
        let (tx, rx) = channel();
        let ep = self.endpoints.clone();
        std::thread::spawn(move || {
            // Each channel reads its own videos with its own sign-in.
            let mut groups: Vec<(Files, Vec<PathBuf>)> = Vec::new();
            for d in dirs {
                let Ok(f) = files.for_project(&d) else {
                    continue;
                };
                match groups.iter_mut().find(|(g, _)| *g == f) {
                    Some((_, v)) => v.push(d),
                    None => groups.push((f, vec![d])),
                }
            }
            let r = groups
                .iter()
                .filter(|(f, _)| f.token.exists())
                .try_fold(0, |n, (f, d)| {
                    Uploader::new(f, ep.clone())
                        .and_then(|u| u.refresh(d))
                        .map(|r| n + r.read)
                })
                .map_err(|e| e.to_string());
            let r = match r {
                Err(e) if quiet => {
                    tracing::warn!("reading the stats from YouTube: {e}");
                    Ok(0)
                }
                r => r,
            };
            let _ = tx.send(r);
        });
        self.refreshing = Some(rx);
        true
    }

    fn push(&mut self, dir: PathBuf, thumbnail: bool) {
        let Some(files) = self.files() else { return };
        let (tx, rx) = channel();
        let (ep, d) = (self.endpoints.clone(), dir.clone());
        std::thread::spawn(move || {
            let r = (|| -> Result<Pushed, String> {
                let files = files.for_project(&d).map_err(|e| e.to_string())?;
                let up = Uploader::new(&files, ep).map_err(|e| e.to_string())?;
                let project = vodsmith_core::io::load(&vodsmith_core::io::ProjectPaths::new(&d))
                    .map_err(|e| format!("{e:#}"))?;
                let done = up
                    .push(&d, &project, true, true, thumbnail)
                    .map_err(|e| e.to_string())?;
                if !done.sent.is_empty() || done.thumbnail_set {
                    nox_comment(&d, &format!("**Updated on YouTube** {}", done.summary()));
                }
                Ok(done)
            })();
            let _ = tx.send(r);
        });
        self.pushing = Some((dir, rx));
    }

    /// Something is talking to YouTube (other than an upload).
    fn busy(&self) -> bool {
        self.finding.is_some()
            || self.linking.is_some()
            || self.refreshing.is_some()
            || self.pushing.is_some()
    }

    #[cfg(test)]
    pub fn connected(&self) -> bool {
        self.overview.as_ref().is_some_and(|o| o.connected)
    }

    /// An upload is under way (the app keeps repainting and asks before
    /// quitting).
    pub fn is_uploading(&self) -> bool {
        self.running.is_some()
    }

    /// `YouTube 42 %` for the top bar while uploading; `YouTube: 2 waiting
    /// for quota` while uploads are held.
    pub fn chip(&self) -> Option<String> {
        let Some(r) = self.running.as_ref() else {
            return (!self.held.is_empty())
                .then(|| format!("YouTube: {} waiting for quota", self.held.len()));
        };
        let total = r.total.load(Ordering::Relaxed).max(1);
        let pct = r.sent.load(Ordering::Relaxed) * 100 / total;
        Some(format!("YouTube {pct} %"))
    }

    /// Reads the held uploads once the config folder is known.
    fn load_held(&mut self) {
        if !self.held_loaded
            && let Some(f) = self.files()
        {
            self.held = held::load(&f.held);
            self.held_loaded = true;
        }
    }

    fn save_held(&self) {
        if let Some(f) = self.files()
            && let Err(e) = held::save(&f.held, &self.held)
        {
            tracing::warn!("saving the uploads waiting for quota: {e}");
        }
    }

    /// Holds the upload of `dir` until the quota resets (saved at once).
    fn hold(&mut self, dir: PathBuf, label: String, unscheduled: bool) -> Held {
        self.load_held();
        let h = Held::new(dir, label, unscheduled, now());
        self.held.retain(|x| x.dir != h.dir);
        self.held.push(h.clone());
        self.save_held();
        h
    }

    /// Lets go of the held uploads whose time has come: they wait their
    /// turn behind the others, in the order they were held.
    fn release_due(&mut self, now: i64) {
        if !self.held.iter().any(|h| h.until <= now) {
            return;
        }
        let (due, keep): (Vec<Held>, Vec<Held>) = std::mem::take(&mut self.held)
            .into_iter()
            .partition(|h| h.until <= now);
        self.held = keep;
        self.save_held();
        for h in due {
            if self.running.as_ref().is_some_and(|r| r.dir == h.dir)
                || self.waiting.contains(&h.dir)
            {
                continue;
            }
            self.after_render.retain(|(d, _, _)| *d != h.dir);
            self.after_render
                .push((h.dir.clone(), h.label, h.unscheduled));
            self.waiting.push(h.dir);
        }
    }

    #[cfg(test)]
    pub fn held_for_test(&mut self) -> &mut Vec<Held> {
        self.load_held();
        &mut self.held
    }

    fn refresh(&mut self) {
        if let Some(files) = self.files() {
            let ov = yt::overview(&files);
            // Signed in but the channel lookup failed then: try again on a
            // worker; the next refresh shows the name.
            if ov.connected && ov.channel.is_none() && !self.channel_tried && self.login.is_none() {
                self.channel_tried = true;
                let ep = self.endpoints.clone();
                let files = files.clone();
                std::thread::spawn(move || {
                    if let Err(e) = yt::fill_channel(&files, ep) {
                        tracing::warn!("YouTube channel lookup: {e}");
                    }
                });
            }
            self.overview = Some(ov);
        }
        if self.listing.is_none() {
            let (tx, rx) = channel();
            let library = self.library.clone();
            std::thread::spawn(move || {
                let _ = tx.send(list(library));
            });
            self.listing = Some(rx);
        }
        self.listed = Some(Instant::now());
    }

    /// The render queue finished `dir` and its entry says "Upload when
    /// done": it uploads after the ones before it, private with its
    /// thumbnail and metadata and no publish time. Refused (the toast's
    /// text) when it went up already or is already waiting.
    pub fn upload_after_render(&mut self, dir: PathBuf, label: String) -> Result<(), String> {
        if let Some(id) = upload::load_state(&dir).video_id {
            return Err(format!(
                "{label}: not uploaded, it is on YouTube already (https://youtu.be/{id})"
            ));
        }
        self.load_held();
        let busy = self.running.as_ref().is_some_and(|r| r.dir == dir);
        if busy || self.waiting.contains(&dir) {
            return Err(format!("{label}: its upload is already under way"));
        }
        if let Some(h) = self.held.iter().find(|h| h.dir == dir) {
            return Err(format!(
                "{label}: already waiting for the quota; it uploads after {}",
                h.until_local()
            ));
        }
        if self.files().is_none() {
            return Err(format!(
                "{label}: not uploaded, cannot find the config directory"
            ));
        }
        self.after_render.retain(|(d, _, _)| *d != dir);
        self.after_render.push((dir.clone(), label, true));
        if self.running.is_none() {
            self.start(dir);
        } else {
            self.waiting.push(dir);
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn uploads_for_test(&self) -> (Option<PathBuf>, Vec<PathBuf>) {
        (
            self.running.as_ref().map(|r| r.dir.clone()),
            self.waiting.clone(),
        )
    }

    fn start(&mut self, dir: PathBuf) {
        let Some(files) = self.files() else { return };
        let queued = self
            .after_render
            .iter()
            .position(|(d, _, _)| *d == dir)
            .map(|i| self.after_render.remove(i));
        let unscheduled = queued.as_ref().is_some_and(|q| q.2);
        // "Start over": a new session instead of the saved one.
        let again = self.start_over.as_ref() == Some(&dir);
        if again {
            self.start_over = None;
        }
        let label = queued.map(|q| q.1).unwrap_or_else(|| {
            self.rows
                .iter()
                .find(|r| r.dir == dir)
                .map_or_else(|| dir.display().to_string(), |r| r.label.clone())
        });
        let sent = Arc::new(AtomicU64::new(0));
        let total = Arc::new(AtomicU64::new(0));
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = channel();
        let (s, t, c, d, ep) = (
            sent.clone(),
            total.clone(),
            cancel.clone(),
            dir.clone(),
            self.endpoints.clone(),
        );
        std::thread::spawn(move || {
            let yt_err = |e: yt::YtError| {
                let restart = matches!(
                    e,
                    yt::YtError::SessionChanged { .. } | yt::YtError::DamagedHistory { .. }
                );
                (e.to_string(), e.is_quota(), restart)
            };
            let r = (|| -> Result<Uploaded, (String, bool, bool)> {
                // The project's channel, as it is when the upload starts (a
                // held upload too).
                let files = files.for_project(&d).map_err(yt_err)?;
                let up = Uploader::new(&files, ep).map_err(yt_err)?;
                let mut progress = |a, b| {
                    s.store(a, Ordering::Relaxed);
                    t.store(b, Ordering::Relaxed);
                };
                let project = vodsmith_core::io::load(&vodsmith_core::io::ProjectPaths::new(&d))
                    .map_err(|e| (format!("{e:#}"), false, false))?;
                let mut opts = if unscheduled {
                    upload::unscheduled()
                } else {
                    UploadOptions::default()
                };
                opts.again = again;
                let plan = upload::plan(&d, &project, &opts).map_err(yt_err)?;
                let done = up
                    .upload(&d, &plan, &opts, &c, &mut progress)
                    .map_err(yt_err)?;
                // The video's Nox card, when it has one: the comment, and
                // it waits for scheduling (Waiting Scheduling).
                if let Err(e) = vodsmith_api::hooks::uploaded(&d, &done.comment()) {
                    tracing::warn!("Nox card after the upload: {e}");
                }
                vodsmith_api::hooks::refresh(&d);
                Ok(done)
            })();
            let _ = tx.send(r);
        });
        self.running = Some(Running {
            dir,
            label,
            unscheduled,
            sent,
            total,
            cancel,
            rx,
        });
    }

    fn connect(&mut self) {
        let Some(files) = self.files() else { return };
        let (tx, rx) = channel();
        let ep = self.endpoints.clone();
        std::thread::spawn(move || {
            let r = (|| -> Result<String, String> {
                // The shared client; the channel signed in to joins the list
                // (signing in again to one on it replaces its sign-in).
                let shared = Files::in_dir(&files.config);
                let client = oauth::load_client(&shared.client).map_err(|e| e.to_string())?;
                let login = oauth::begin(&ep, &client).map_err(|e| e.to_string())?;
                let _ = tx.send(LoginMsg::Url(login.url.clone()));
                let token = login
                    .finish(&yt::Http::new(), Duration::from_secs(300))
                    .map_err(|e| e.to_string())?;
                let added = channels::add(&files.config, token, None, None, ep)
                    .map_err(|e| e.to_string())?;
                Ok(added.channel.label())
            })();
            let _ = tx.send(LoginMsg::Done(r));
        });
        self.login = Some(rx);
        self.login_url = None;
    }

    fn poll(&mut self, out: &mut YoutubeOut) {
        if let Some(rx) = &self.listing {
            match rx.try_recv() {
                Ok(rows) => {
                    self.rows = rows;
                    self.listing = None;
                }
                Err(TryRecvError::Disconnected) => self.listing = None,
                Err(TryRecvError::Empty) => {}
            }
        }
        while let Some(rx) = &self.login {
            match rx.try_recv() {
                Ok(LoginMsg::Url(url)) => {
                    if self.spawn_programs && vodsmith_media::dirs::desktop_allowed() {
                        let _ = crate::desktop::spawn_detached(
                            std::process::Command::new("xdg-open").arg(&url),
                        );
                    }
                    self.launched.push(url.clone());
                    self.login_url = Some(url);
                }
                Ok(LoginMsg::Done(r)) => {
                    self.login = None;
                    self.login_url = None;
                    match r {
                        Ok(channel) => out
                            .toasts
                            .push((format!("Connected to YouTube: {channel}"), false)),
                        Err(e) => out.toasts.push((format!("YouTube sign-in: {e}"), true)),
                    }
                    self.listed = None;
                }
                Err(TryRecvError::Disconnected) => self.login = None,
                Err(TryRecvError::Empty) => break,
            }
        }
        if let Some(r) = &self.running {
            match r.rx.try_recv() {
                Ok(result) => {
                    let label = r.label.clone();
                    let dir = r.dir.clone();
                    let unscheduled = r.unscheduled;
                    self.running = None;
                    match result {
                        Ok(done) => {
                            let mut text = format!("{label}: uploaded {}", done.url);
                            if let Some(w) = done.warnings.first() {
                                text.push_str(&format!(" ({w})"));
                            }
                            out.toasts.push((text, false));
                            self.errors.retain(|(d, _)| *d != dir);
                            self.restartable.retain(|d| *d != dir);
                        }
                        Err((_, true, _)) => {
                            self.errors.retain(|(d, _)| *d != dir);
                            let h = self.hold(dir, label.clone(), unscheduled);
                            out.toasts.push((
                                format!(
                                    "{label}: not enough YouTube quota left today; it uploads by itself after the reset ({})",
                                    h.until_local()
                                ),
                                false,
                            ));
                        }
                        Err((e, false, restart)) => {
                            out.toasts.push((format!("{label}: {e}"), true));
                            self.errors.retain(|(d, _)| *d != dir);
                            self.restartable.retain(|d| *d != dir);
                            if restart {
                                self.restartable.push(dir.clone());
                            }
                            self.errors.push((dir, e));
                        }
                    }
                    self.listed = None;
                }
                Err(TryRecvError::Disconnected) => self.running = None,
                Err(TryRecvError::Empty) => {}
            }
        }
        if let Some(rx) = &self.finding {
            match rx.try_recv() {
                Ok(Ok(p)) => {
                    if p.is_empty() {
                        out.toasts
                            .push(("No new matches on the channel.".to_string(), false));
                    }
                    // Unsure matches (a short by its length alone) start unticked.
                    self.proposals = Some(
                        p.into_iter()
                            .map(|p| {
                                let on = !p.unsure;
                                (p, on)
                            })
                            .collect(),
                    );
                    self.finding = None;
                }
                Ok(Err(e)) => {
                    out.toasts.push((format!("Finding videos: {e}"), true));
                    self.finding = None;
                }
                Err(TryRecvError::Disconnected) => self.finding = None,
                Err(TryRecvError::Empty) => {}
            }
        }
        if let Some(rx) = &self.linking {
            match rx.try_recv() {
                Ok(r) => {
                    match r {
                        Ok(n) => out.toasts.push((
                            format!("Linked {n} video{}", if n == 1 { "" } else { "s" }),
                            false,
                        )),
                        Err(e) => out.toasts.push((format!("Linking: {e}"), true)),
                    }
                    self.linking = None;
                    self.proposals = None;
                    self.listed = None;
                }
                Err(TryRecvError::Disconnected) => self.linking = None,
                Err(TryRecvError::Empty) => {}
            }
        }
        if let Some(rx) = &self.refreshing {
            match rx.try_recv() {
                Ok(r) => {
                    if let Err(e) = r {
                        out.toasts
                            .push((format!("Reading the videos from YouTube: {e}"), true));
                    }
                    self.refreshing = None;
                    self.listed = None;
                }
                Err(TryRecvError::Disconnected) => self.refreshing = None,
                Err(TryRecvError::Empty) => {}
            }
        }
        if let Some((dir, rx)) = &self.pushing {
            match rx.try_recv() {
                Ok(r) => {
                    let label = self
                        .rows
                        .iter()
                        .find(|x| x.dir == *dir)
                        .map_or_else(|| dir.display().to_string(), |x| x.label.clone());
                    match r {
                        Ok(done) => out
                            .toasts
                            .push((format!("{label}: {}", done.summary()), false)),
                        Err(e) => out.toasts.push((format!("{label}: {e}"), true)),
                    }
                    self.pushing = None;
                    self.listed = None;
                }
                Err(TryRecvError::Disconnected) => self.pushing = None,
                Err(TryRecvError::Empty) => {}
            }
        }
        self.load_held();
        self.release_due(now());
        if self.running.is_none() && !self.waiting.is_empty() {
            let next = self.waiting.remove(0);
            self.start(next);
        }
    }

    pub fn update(&mut self, ctx: &Context) -> YoutubeOut {
        let mut out = YoutubeOut::default();
        self.poll(&mut out);
        if self.running.is_some() || self.login.is_some() || self.listing.is_some() || self.busy() {
            ctx.request_repaint_after(Duration::from_millis(250));
        } else if !self.held.is_empty() {
            // Wake up to let them go after the reset.
            ctx.request_repaint_after(Duration::from_secs(30));
        }
        if !self.window {
            return out;
        }
        if self
            .listed
            .is_none_or(|t| t.elapsed() > Duration::from_secs(10))
        {
            self.refresh();
        }
        // Once per opening: the linked videos' views and text, when listed.
        if !self.refreshed
            && self.listing.is_none()
            && self.overview.as_ref().is_some_and(|o| o.connected)
            && self.rows.iter().any(|r| r.state.video_id.is_some())
        {
            self.refreshed = true;
            self.refresh_linked();
        }
        self.show(ctx);
        out
    }

    fn show(&mut self, ctx: &Context) {
        let mut window = true;
        let mut actions = Vec::new();
        let files = self.files();
        egui::Window::new("YouTube uploads")
            .id(Id::NULL.with("vodsmith_youtube"))
            .open(&mut window)
            .collapsible(false)
            .default_width(680.0)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .show(ctx, |ui| {
                let ov = self.overview.clone();
                let connected = ov.as_ref().is_some_and(|o| o.connected);
                let busy = self.busy();
                self.connection_ui(ui, ov.as_ref(), files.as_ref(), busy, &mut actions);
                self.proposals_ui(ui, busy, &mut actions);
                ui.separator();
                let resets = ov
                    .as_ref()
                    .map_or_else(String::new, |o| o.quota.resets_local.clone());
                let rc = RowCtx {
                    connected,
                    busy,
                    remaining: ov.as_ref().map_or(0, |o| o.quota.remaining),
                    inserts_left: ov.as_ref().map_or(0, |o| o.quota.inserts_left),
                    resets: &resets,
                };
                self.rows_ui(ui, rc, &mut actions);
            });
        if !window {
            actions.push(Action::Close);
        }
        self.dispatch(actions);
    }

    /// The top of the window: the sign-in state with "Connect…" (or how to
    /// get a client), today's quota and, once connected, "Link published
    /// videos…" and "Refresh from YouTube" with what is being done.
    fn connection_ui(
        &self,
        ui: &mut egui::Ui,
        ov: Option<&Overview>,
        files: Option<&Files>,
        busy: bool,
        actions: &mut Vec<Action>,
    ) {
        let connected = ov.is_some_and(|o| o.connected);
        if let Some(o) = ov.filter(|o| !o.channels.is_empty()) {
            self.channels_ui(ui, o, busy, actions);
        }
        match ov {
            Some(o) if !o.channels.is_empty() => {}
            Some(o) if o.connected => {
                ui.label(
                    RichText::new(format!(
                        "Connected to {}",
                        o.channel.as_deref().unwrap_or("YouTube")
                    ))
                    .color(theme::TEXT),
                );
            }
            Some(o) if o.client => {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Not connected.").color(theme::TEXT));
                    let busy = self.login.is_some();
                    if ui
                        .add_enabled(!busy, egui::Button::new("Connect\u{2026}"))
                        .on_hover_text("Sign in to the channel in the browser")
                        .clicked()
                    {
                        actions.push(Action::Connect);
                    }
                });
                if let Some(url) = &self.login_url {
                    ui.label(
                        RichText::new("Waiting for the browser. If it did not open, visit:")
                            .color(theme::TEXT_MUTED)
                            .small(),
                    );
                    ui.add(egui::Label::new(RichText::new(url).small()).wrap());
                }
            }
            _ => {
                ui.label(RichText::new("Not connected.").color(theme::TEXT));
                ui.label(
                    RichText::new(format!(
                        "Make a \"Desktop app\" OAuth client in Google Cloud (APIs & Services > Credentials, with the YouTube Data API v3 enabled), save its JSON as {} and press Connect.",
                        files.map_or_else(String::new, |f| f.client.display().to_string())
                    ))
                    .color(theme::TEXT_MUTED)
                    .small(),
                );
            }
        }
        if let Some(o) = ov.filter(|o| o.channels.is_empty()) {
            ui.label(
                RichText::new(o.quota.line())
                    .color(theme::TEXT_MUTED)
                    .small(),
            );
        }
        if connected {
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(!busy, egui::Button::new("Link published videos\u{2026}"))
                    .on_hover_text(
                        "Find the channel's videos (uploaded in Studio too) that match \
                         projects not linked yet, by title, length and episode number",
                    )
                    .clicked()
                {
                    actions.push(Action::FindLinks);
                }
                if ui
                    .add_enabled(!busy, egui::Button::new("Refresh from YouTube"))
                    .on_hover_text("Read the linked videos again: views, title, privacy")
                    .clicked()
                {
                    actions.push(Action::RefreshLinked);
                }
                let doing = if self.finding.is_some() {
                    Some("Looking through the channel\u{2026}")
                } else if self.linking.is_some() {
                    Some("Linking\u{2026}")
                } else if self.refreshing.is_some() {
                    Some("Reading the videos from YouTube\u{2026}")
                } else if self.pushing.is_some() {
                    Some("Updating on YouTube\u{2026}")
                } else {
                    None
                };
                if let Some(t) = doing {
                    ui.spinner();
                    ui.label(RichText::new(t).color(theme::TEXT_MUTED).small());
                }
            });
        }
    }

    /// The channels, one line each with its quota (shared by the channels on
    /// one client), "Make default" and "Remove", and "Connect another
    /// channel…".
    fn channels_ui(&self, ui: &mut egui::Ui, o: &Overview, busy: bool, actions: &mut Vec<Action>) {
        ui.label(
            RichText::new("YouTube channels")
                .color(theme::TEXT)
                .strong(),
        );
        for c in &o.channels {
            ui.horizontal(|ui| {
                let name = c.title.as_deref().unwrap_or(&c.id);
                let mut text = format!("{name} ({})", c.id);
                if c.default {
                    text.push_str(" \u{b7} default");
                }
                if c.own_client {
                    text.push_str(" \u{b7} own client");
                }
                ui.label(RichText::new(text).color(theme::TEXT));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if self.confirm_remove.as_deref() == Some(c.id.as_str()) {
                        if widgets::button(ui, "Cancel").clicked() {
                            actions.push(Action::ConfirmRemove(None));
                        }
                        if widgets::button(ui, "Remove it")
                            .on_hover_text("Forget its sign-in; its videos stay on YouTube")
                            .clicked()
                        {
                            actions.push(Action::RemoveChannel(c.id.clone()));
                        }
                        return;
                    }
                    if ui
                        .add_enabled(!busy, egui::Button::new("Remove"))
                        .on_hover_text("Forget the channel's sign-in")
                        .clicked()
                    {
                        actions.push(Action::ConfirmRemove(Some(c.id.clone())));
                    }
                    if !c.default
                        && widgets::button(ui, "Make default")
                            .on_hover_text("Videos whose series names no channel go here")
                            .clicked()
                    {
                        actions.push(Action::MakeDefault(c.id.clone()));
                    }
                });
            });
            let line = if c.connected {
                c.quota.line()
            } else {
                "not signed in: Connect another channel and pick it".to_string()
            };
            ui.label(RichText::new(line).color(theme::TEXT_MUTED).small());
        }
        ui.horizontal(|ui| {
            let signing = self.login.is_some();
            if ui
                .add_enabled(
                    o.client && !signing,
                    egui::Button::new("Connect another channel\u{2026}"),
                )
                .on_hover_text(
                    "Sign in in the browser and pick the channel; it shares the OAuth \
                     client and its daily quota",
                )
                .clicked()
            {
                actions.push(Action::Connect);
            }
        });
        if let Some(url) = &self.login_url {
            ui.label(
                RichText::new("Waiting for the browser. If it did not open, visit:")
                    .color(theme::TEXT_MUTED)
                    .small(),
            );
            ui.add(egui::Label::new(RichText::new(url).small()).wrap());
        }
    }

    /// The matches "Link published videos…" found, a tick each, with
    /// "Link n" and Cancel.
    fn proposals_ui(&mut self, ui: &mut egui::Ui, busy: bool, actions: &mut Vec<Action>) {
        let Some(props) = &mut self.proposals else {
            return;
        };
        if props.is_empty() {
            return;
        }
        ui.add_space(theme::SP_6);
        ui.label(
            RichText::new("Matches on the channel (untick the wrong ones):").color(theme::TEXT),
        );
        for (p, on) in props.iter_mut() {
            ui.checkbox(
                on,
                RichText::new(format!(
                    "{}  \u{2192}  {} ({}; {}{})",
                    p.project_title,
                    p.video.title,
                    p.video.privacy,
                    p.reason,
                    if p.unsure { "; unsure, check it" } else { "" }
                ))
                .small()
                .color(if p.unsure {
                    theme::EV_LEVEL
                } else {
                    theme::TEXT
                }),
            );
        }
        let n = props.iter().filter(|(_, on)| *on).count();
        ui.horizontal(|ui| {
            if ui
                .add_enabled(n > 0 && !busy, egui::Button::new(format!("Link {n}")))
                .clicked()
            {
                actions.push(Action::SaveLinks(
                    props
                        .iter()
                        .filter(|(_, on)| *on)
                        .map(|(p, _)| p.clone())
                        .collect(),
                ));
            }
            if widgets::button(ui, "Cancel").clicked() {
                actions.push(Action::DropLinks);
            }
        });
    }

    /// The rendered videos, one row each, with the open "Update on
    /// YouTube…" panel under its row.
    fn rows_ui(&mut self, ui: &mut egui::Ui, rc: RowCtx, actions: &mut Vec<Action>) {
        if self.rows.is_empty() {
            let text = if self.listing.is_some() {
                "Looking for rendered videos\u{2026}"
            } else {
                "No rendered videos in the library."
            };
            ui.label(RichText::new(text).color(theme::TEXT_MUTED));
        }
        let ov = self.overview.clone();
        egui::ScrollArea::vertical()
            .max_height(460.0)
            .show(ui, |ui| {
                for row in &self.rows {
                    // The row's own channel: its sign-in and its client's quota.
                    let rc = match ov.as_ref().filter(|o| !o.channels.is_empty()) {
                        Some(o) => match channel_of(o, row.channel.as_deref()) {
                            Some(c) => RowCtx {
                                connected: c.connected,
                                remaining: c.quota.remaining,
                                inserts_left: c.quota.inserts_left,
                                ..rc
                            },
                            None => RowCtx {
                                connected: false,
                                ..rc
                            },
                        },
                        None => rc,
                    };
                    ui.horizontal(|ui| {
                        self.row_status_ui(ui, row);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            self.row_buttons_ui(ui, row, rc, actions);
                        });
                    });
                    if let Some((d, thumb)) = &mut self.confirm
                        && *d == row.dir
                    {
                        let mut send = None;
                        let mut close = None;
                        update_panel(ui, row, thumb, rc.remaining, &mut send, &mut close);
                        if let Some((d, thumb)) = send {
                            actions.push(Action::Send(d, thumb));
                        }
                        if let Some(d) = close {
                            actions.push(Action::ToggleConfirm(d));
                        }
                    }
                    ui.separator();
                }
            });
    }

    /// A row's left side: its label, its plan and where its upload stands.
    fn row_status_ui(&self, ui: &mut egui::Ui, row: &Row) {
        let running = self.running.as_ref().filter(|r| r.dir == row.dir);
        let queued = self.waiting.contains(&row.dir);
        let held_until = self
            .held
            .iter()
            .find(|h| h.dir == row.dir)
            .map(Held::until_local);
        ui.vertical(|ui| {
            ui.label(RichText::new(&row.label).color(theme::TEXT).strong());
            if let Some(o) = self.overview.as_ref().filter(|o| o.channels.len() > 1) {
                let to = match channel_of(o, row.channel.as_deref()) {
                    Some(c) => c.title.clone().unwrap_or_else(|| c.id.clone()),
                    None => format!("{} (not connected)", row.channel.as_deref().unwrap_or("?")),
                };
                ui.label(
                    RichText::new(format!("channel: {to}"))
                        .color(theme::TEXT_MUTED)
                        .small(),
                );
            }
            if let Ok(p) = &row.plan {
                let when = match &p.publish_local {
                    Some(t) => format!("private, publishes {t}"),
                    None => p.privacy.as_str().to_string(),
                };
                let thumb = if p.thumbnail.is_some() {
                    "thumbnail"
                } else {
                    "no thumbnail"
                };
                ui.label(
                    RichText::new(format!(
                        "{} \u{b7} {} \u{b7} {when} \u{b7} {thumb}",
                        p.video.file_name().unwrap_or_default().to_string_lossy(),
                        gb(p.size)
                    ))
                    .color(theme::TEXT_MUTED)
                    .small(),
                );
                for w in &p.warnings {
                    ui.label(RichText::new(w).color(theme::EV_LEVEL).small());
                }
            }
            let (text, color) = if let Some(r) = running {
                let total = r.total.load(Ordering::Relaxed);
                let sent = r.sent.load(Ordering::Relaxed);
                let pct = sent * 100 / total.max(1);
                (
                    format!("uploading {pct} % ({} of {})", gb(sent), gb(total)),
                    theme::ACCENT,
                )
            } else if queued {
                ("waiting to upload".to_string(), theme::TEXT_MUTED)
            } else if let Some(t) = &held_until {
                (
                    format!("waiting for quota: uploads by itself after the reset ({t})"),
                    theme::TEXT_MUTED,
                )
            } else if let Some(id) = &row.state.video_id {
                let how = if row.state.linked_at.is_some() {
                    "on YouTube"
                } else {
                    "uploaded"
                };
                let seen = row.state.remote.as_ref().map_or_else(String::new, |r| {
                    format!(" ({}, {} views)", r.privacy, r.views)
                });
                match row.changes.as_ref().filter(|c| c.text.any()) {
                    Some(c) => (
                        format!(
                            "{how} https://youtu.be/{id}{seen}; {} differs from YouTube",
                            c.text.names().join(", ")
                        ),
                        theme::EV_LEVEL,
                    ),
                    None => (
                        format!("{how} https://youtu.be/{id}{seen}"),
                        theme::TEXT_MUTED,
                    ),
                }
            } else if row.state.session.is_some() {
                (
                    format!(
                        "stopped at {} %: Upload carries on",
                        row.state.sent * 100 / row.state.size.max(1)
                    ),
                    theme::EV_LEVEL,
                )
            } else if let Err(e) = &row.plan {
                (e.clone(), theme::EV_DEATH)
            } else {
                ("not uploaded".to_string(), theme::TEXT_MUTED)
            };
            ui.label(RichText::new(text).color(color).small());
            if let Some((_, e)) = self.errors.iter().find(|(d, _)| *d == row.dir) {
                ui.label(
                    RichText::new(format!("last try: {e}"))
                        .color(theme::EV_DEATH)
                        .small(),
                );
            }
        });
    }

    /// A row's right side: Cancel while it uploads, "Don't upload" while it
    /// waits, "Update on YouTube…" once on YouTube, else Upload (or "Upload
    /// after reset" short of quota) and "Start over" when it can.
    fn row_buttons_ui(&self, ui: &mut egui::Ui, row: &Row, rc: RowCtx, actions: &mut Vec<Action>) {
        let RowCtx {
            connected,
            busy,
            remaining,
            inserts_left,
            resets,
        } = rc;
        if self.running.as_ref().is_some_and(|r| r.dir == row.dir) {
            if widgets::button(ui, "Cancel").clicked() {
                actions.push(Action::Cancel);
            }
            return;
        }
        if self.waiting.contains(&row.dir) || self.held.iter().any(|h| h.dir == row.dir) {
            if widgets::button(ui, "Don't upload").clicked() {
                actions.push(Action::Unqueue(row.dir.clone()));
            }
            return;
        }
        if row.state.video_id.is_some() {
            if self.pushing.as_ref().is_some_and(|(d, _)| *d == row.dir) {
                ui.spinner();
                return;
            }
            let why = if connected {
                "Send the title, description, tags or thumbnail to the video"
            } else {
                "Connect to YouTube first"
            };
            if ui
                .add_enabled(
                    connected && !busy,
                    egui::Button::new("Update on YouTube\u{2026}"),
                )
                .on_hover_text(why)
                .on_disabled_hover_text(why)
                .clicked()
            {
                actions.push(Action::ToggleConfirm(row.dir.clone()));
            }
            return;
        }
        let cost = row.plan.as_ref().map_or(0, |p| p.cost);
        let resuming = row.state.session.is_some();
        let ok =
            connected && row.plan.is_ok() && (resuming || (inserts_left > 0 && remaining >= cost));
        let needs = format!("1 video insert and {cost} units");
        let why = if !connected {
            "Connect to YouTube first".to_string()
        } else if let Err(e) = &row.plan {
            e.clone()
        } else if !ok {
            format!("Not enough quota today ({needs} needed)")
        } else {
            format!("Takes {needs} of today's quota")
        };
        if connected && row.plan.is_ok() && !ok {
            // Not enough quota today: hold it for the reset.
            let why = format!(
                "Not enough quota today ({needs} needed): it uploads by itself after the reset ({resets})"
            );
            if widgets::button(ui, "Upload after reset")
                .on_hover_text(why)
                .clicked()
            {
                actions.push(Action::Hold(row.dir.clone(), row.label.clone()));
            }
            return;
        }
        if ui
            .add_enabled(ok, egui::Button::new("Upload"))
            .on_hover_text(&why)
            .on_disabled_hover_text(&why)
            .clicked()
        {
            actions.push(Action::Upload(row.dir.clone()));
        }
        // The saved session was started with other
        // settings: a new one (the old is dropped).
        if self.restartable.contains(&row.dir)
            && row.state.video_id.is_none()
            && widgets::button(ui, "Start over")
                .on_hover_text(
                    "Upload from the start in a new session with the \
                     current title, description, privacy and publish time \
                     (the unfinished one is dropped; costs the upload's \
                     quota again)",
                )
                .clicked()
        {
            actions.push(Action::StartOver(row.dir.clone()));
        }
    }

    /// Carries out what the window's clicks asked for. Of each kind of
    /// action only the frame's last click counts, and the kinds are done in
    /// the order of `Action::rank`. "Start over" starts its own upload, so a
    /// plain Upload of the same frame is dropped: one frame starts or queues
    /// at most one upload.
    fn dispatch(&mut self, mut actions: Vec<Action>) {
        actions.reverse();
        actions.sort_by_key(Action::rank);
        actions.dedup_by_key(|a| a.rank());
        if actions.iter().any(|a| matches!(a, Action::StartOver(_))) {
            actions.retain(|a| !matches!(a, Action::Upload(_)));
        }
        for action in actions {
            match action {
                Action::Close => self.window = false,
                Action::Connect => self.connect(),
                Action::FindLinks => self.find_links(),
                Action::RefreshLinked => self.refresh_linked(),
                Action::DropLinks => self.proposals = None,
                Action::SaveLinks(chosen) => self.save_links(chosen),
                Action::ToggleConfirm(d) => {
                    self.confirm = match &self.confirm {
                        Some((open, _)) if *open == d => None,
                        _ => Some((d, false)),
                    };
                }
                Action::Send(d, thumb) => {
                    self.confirm = None;
                    self.push(d, thumb);
                }
                Action::Cancel => {
                    if let Some(r) = &self.running {
                        r.cancel.store(true, Ordering::Relaxed);
                    }
                }
                Action::Unqueue(d) => {
                    self.waiting.retain(|w| *w != d);
                    self.after_render.retain(|(w, _, _)| *w != d);
                    if self.held.iter().any(|h| h.dir == d) {
                        self.held.retain(|h| h.dir != d);
                        self.save_held();
                    }
                }
                Action::Hold(d, label) => {
                    self.hold(d, label, false);
                }
                Action::StartOver(d) => {
                    self.restartable.retain(|x| *x != d);
                    self.start_over = Some(d.clone());
                    self.upload_or_wait(d);
                }
                Action::Upload(d) => self.upload_or_wait(d),
                Action::ConfirmRemove(id) => self.confirm_remove = id,
                Action::MakeDefault(id) => {
                    if let Some(f) = self.files()
                        && let Err(e) = channels::set_default(&f.config, &id)
                    {
                        tracing::warn!("making {id} the default channel: {e}");
                    }
                    self.listed = None;
                }
                Action::RemoveChannel(id) => {
                    self.confirm_remove = None;
                    if let Some(f) = self.files()
                        && let Err(e) = channels::remove(&f.config, &id)
                    {
                        tracing::warn!("removing the channel {id}: {e}");
                    }
                    self.listed = None;
                }
            }
        }
    }

    /// Starts the upload of `dir`, or has it wait its turn behind the one
    /// running (once).
    fn upload_or_wait(&mut self, dir: PathBuf) {
        if self.running.is_none() {
            self.start(dir);
        } else if !self.waiting.contains(&dir) {
            self.waiting.push(dir);
        }
    }
}

/// What a click in the uploads window asks for: drawn first, then carried
/// out by `YoutubeUi::dispatch`.
#[derive(Debug)]
enum Action {
    /// The window was closed.
    Close,
    /// "Connect…": the sign-in in the browser.
    Connect,
    /// "Link published videos…".
    FindLinks,
    /// "Refresh from YouTube".
    RefreshLinked,
    /// Cancel under the matches.
    DropLinks,
    /// "Link n": the ticked matches.
    SaveLinks(Vec<Proposal>),
    /// "Update on YouTube…" or its Cancel: opens or closes the row's panel.
    ToggleConfirm(PathBuf),
    /// "Send to YouTube", with the thumbnail tick.
    Send(PathBuf, bool),
    /// Cancel of the running upload.
    Cancel,
    /// "Don't upload": out of the queue or the held ones.
    Unqueue(PathBuf),
    /// "Upload after reset", with the row's label.
    Hold(PathBuf, String),
    /// "Start over": the upload again in a new session.
    StartOver(PathBuf),
    /// "Upload".
    Upload(PathBuf),
    /// "Remove" on a channel (asks first), or its Cancel.
    ConfirmRemove(Option<String>),
    /// "Remove it": forget the channel.
    RemoveChannel(String),
    /// "Make default" on a channel.
    MakeDefault(String),
}

impl Action {
    /// The order the kinds are carried out in, when one frame has several:
    /// "Start over" before Upload, as both start an upload.
    fn rank(&self) -> u8 {
        match self {
            Action::Close => 0,
            Action::Connect => 1,
            Action::FindLinks => 2,
            Action::RefreshLinked => 3,
            Action::DropLinks => 4,
            Action::SaveLinks(_) => 5,
            Action::ToggleConfirm(_) => 6,
            Action::Send(..) => 7,
            Action::Cancel => 8,
            Action::Unqueue(_) => 9,
            Action::Hold(..) => 10,
            Action::StartOver(_) => 11,
            Action::Upload(_) => 12,
            Action::ConfirmRemove(_) => 13,
            Action::RemoveChannel(_) => 14,
            Action::MakeDefault(_) => 15,
        }
    }
}

/// The window-wide state each row's buttons depend on.
#[derive(Clone, Copy)]
struct RowCtx<'a> {
    connected: bool,
    busy: bool,
    /// Units left today.
    remaining: u32,
    /// `videos.insert` calls left today.
    inserts_left: u32,
    resets: &'a str,
}

/// The first line where `local` and `remote` differ, shortened.
fn first_difference(local: &str, remote: &str) -> String {
    let (a, b): (Vec<&str>, Vec<&str>) = (local.lines().collect(), remote.lines().collect());
    for i in 0..a.len().max(b.len()) {
        let (x, y) = (
            a.get(i).map(|l| l.trim_end()),
            b.get(i).map(|l| l.trim_end()),
        );
        if x != y {
            let cut = |s: Option<&str>| {
                let s = s.unwrap_or("(nothing)");
                if s.chars().count() > 60 {
                    format!("{}\u{2026}", s.chars().take(60).collect::<String>())
                } else {
                    s.to_string()
                }
            };
            return format!("line {}: {:?} \u{2192} {:?}", i + 1, cut(y), cut(x));
        }
    }
    String::new()
}

/// Under a linked row: what "Update on YouTube" would send, from the last
/// snapshot, a tick for the thumbnail and Send / Cancel.
fn update_panel(
    ui: &mut egui::Ui,
    row: &Row,
    thumb: &mut bool,
    remaining: u32,
    send: &mut Option<(PathBuf, bool)>,
    close: &mut Option<PathBuf>,
) {
    let muted = |t: String| RichText::new(t).color(theme::TEXT_MUTED).small();
    egui::Frame::group(ui.style()).show(ui, |ui| {
        let Some(c) = &row.changes else {
            ui.label(muted(
                "Not read from YouTube yet: Refresh from YouTube first.".into(),
            ));
            return;
        };
        match &c.remote {
            None => {
                ui.label(muted(
                    "Not read from YouTube yet: Refresh from YouTube first.".into(),
                ));
            }
            Some(r) => {
                if c.text.title {
                    ui.label(muted(format!(
                        "Title: {:?} \u{2192} {:?}",
                        r.title, c.local.title
                    )));
                }
                if c.text.description {
                    ui.label(muted(format!(
                        "Description: {}",
                        first_difference(&c.local.description, &r.description)
                    )));
                }
                if c.text.tags {
                    ui.label(muted(format!(
                        "Tags: {} \u{2192} {}",
                        r.tags.join(", "),
                        c.local.tags.join(", ")
                    )));
                }
                if !c.text.any() {
                    ui.label(muted("Title, description and tags match YouTube.".into()));
                }
            }
        }
        if let Some(s) = &c.schedule {
            ui.label(muted(format!(
                "Publish time: private until {} (the release date)",
                s.local
            )));
        }
        match &c.thumbnail {
            Some(t) => {
                let note = match c.thumbnail_changed {
                    Some(false) => " (already set)",
                    Some(true) => " (changed since it was set)",
                    None => "",
                };
                ui.checkbox(
                    thumb,
                    RichText::new(format!(
                        "Also set the thumbnail: {}{note}",
                        t.file_name().unwrap_or_default().to_string_lossy()
                    ))
                    .small(),
                );
            }
            None => {
                ui.label(muted("No thumbnail to send.".into()));
            }
        }
        for w in &c.warnings {
            ui.label(RichText::new(w).color(theme::EV_LEVEL).small());
        }
        let cost = c.cost(*thumb);
        let nothing = !c.text.any() && c.schedule.is_none() && !*thumb;
        ui.horizontal(|ui| {
            let ok = !nothing && remaining >= cost;
            let why = if nothing {
                "Nothing to send".to_string()
            } else if remaining < cost {
                format!("Not enough quota today ({cost} units needed)")
            } else {
                format!("Costs about {cost} units of today's quota")
            };
            if ui
                .add_enabled(ok, egui::Button::new("Send to YouTube"))
                .on_hover_text(&why)
                .on_disabled_hover_text(&why)
                .clicked()
            {
                *send = Some((row.dir.clone(), *thumb));
            }
            if widgets::button(ui, "Cancel").clicked() {
                *close = Some(row.dir.clone());
            }
            ui.label(muted(why));
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A test error ends with "start a new session" when it stands for a
    /// session started with other settings.
    fn e_restarts(e: &str) -> bool {
        e.ends_with("start a new session")
    }

    /// Makes `ui` look as if the upload of `dir` just ended with `result`.
    fn ended(
        ui: &mut YoutubeUi,
        dir: &std::path::Path,
        label: &str,
        unscheduled: bool,
        result: Result<Uploaded, (String, bool)>,
    ) {
        let (tx, rx) = channel();
        tx.send(result.map_err(|(e, quota)| {
            let restart = e_restarts(&e);
            (e, quota, restart)
        }))
        .unwrap();
        ui.running = Some(Running {
            dir: dir.to_owned(),
            label: label.to_string(),
            unscheduled,
            sent: Arc::default(),
            total: Arc::default(),
            cancel: Arc::default(),
            rx,
        });
    }

    #[test]
    fn a_session_started_otherwise_offers_to_start_over() {
        let cfg = tempfile::tempdir().unwrap();
        let mut ui = YoutubeUi::default();
        ui.use_for_test(Files::in_dir(cfg.path()), cfg.path().join("library"));
        let a = cfg.path().join("a");
        ended(
            &mut ui,
            &a,
            "A #1",
            false,
            Err(("another privacy; start a new session".into(), false)),
        );
        ui.poll(&mut YoutubeOut::default());
        assert_eq!(ui.restartable, vec![a.clone()]);
        // A plain failure does not.
        ended(&mut ui, &a, "A #1", false, Err(("boom".into(), false)));
        ui.poll(&mut YoutubeOut::default());
        assert!(ui.restartable.is_empty());
    }

    #[test]
    fn an_upload_short_of_quota_waits_for_the_reset_also_after_a_restart() {
        let cfg = tempfile::tempdir().unwrap();
        let files = Files::in_dir(cfg.path());
        let lib = cfg.path().join("library");
        let mut ui = YoutubeUi::default();
        ui.use_for_test(files.clone(), lib.clone());
        let a = cfg.path().join("a");
        let b = cfg.path().join("b");

        // Not enough quota: held and saved, not failed.
        ended(
            &mut ui,
            &a,
            "A #1",
            true,
            Err(("not enough YouTube quota".into(), true)),
        );
        let mut out = YoutubeOut::default();
        ui.poll(&mut out);
        assert!(ui.running.is_none());
        assert_eq!(out.toasts.len(), 1);
        assert!(
            out.toasts[0].0.contains("after the reset"),
            "{:?}",
            out.toasts
        );
        assert!(!out.toasts[0].1, "not an error toast");
        assert!(ui.errors.is_empty());
        assert_eq!(ui.chip().as_deref(), Some("YouTube: 1 waiting for quota"));
        let saved = held::load(&files.held);
        assert_eq!(saved.len(), 1);
        assert_eq!(
            (saved[0].dir.as_path(), saved[0].unscheduled),
            (a.as_path(), true)
        );
        assert!(saved[0].until > now());
        let again = ui.upload_after_render(a.clone(), "A #1".into());
        assert!(again.unwrap_err().contains("waiting for the quota"));

        // Any other failure fails as before.
        ended(
            &mut ui,
            &b,
            "B #2",
            false,
            Err(("YouTube: boom".into(), false)),
        );
        let mut out = YoutubeOut::default();
        ui.poll(&mut out);
        assert_eq!(out.toasts, [("B #2: YouTube: boom".to_string(), true)]);
        assert_eq!(ui.errors.len(), 1);
        assert_eq!(held::load(&files.held).len(), 1);

        // An editor opened later still has it, and lets go of it after the
        // reset: it starts with its label and without a publish time.
        let mut later = YoutubeUi::default();
        later.use_for_test(files.clone(), lib);
        later.held_for_test()[0].until = now() - 1;
        let mut out = YoutubeOut::default();
        later.poll(&mut out);
        assert!(held::load(&files.held).is_empty());
        assert!(later.chip().is_some_and(|c| c.starts_with("YouTube ")));
        let r = later.running.as_ref().unwrap();
        assert_eq!(
            (&r.dir, r.label.as_str(), r.unscheduled),
            (&a, "A #1", true)
        );
        // No sign-in in the test: it fails (not held again) without the network.
        let t = Instant::now();
        while later.running.is_some() {
            assert!(t.elapsed() < Duration::from_secs(20), "upload did not end");
            std::thread::sleep(Duration::from_millis(20));
            later.poll(&mut out);
        }
        assert!(later.held.is_empty());
        assert_eq!(later.errors.len(), 1);
    }
    #[test]
    fn a_held_upload_starts_on_its_own_channel() {
        use std::io::{BufRead, BufReader, Write};
        use vodsmith_api::youtube::channels::{self, Channel, Registry};

        let cfg = tempfile::tempdir().unwrap();
        let config = cfg.path();
        std::fs::write(
            Files::in_dir(config).client,
            r#"{"installed":{"client_id":"shared.apps","client_secret":"s"}}"#,
        )
        .unwrap();
        let reg = Registry {
            default: Some("main".into()),
            channels: ["main", "second"]
                .map(|id| Channel {
                    id: id.into(),
                    ..Channel::default()
                })
                .to_vec(),
        };
        reg.save(config).unwrap();
        for c in &reg.channels {
            oauth::save_token(
                &channels::files_of(config, c).token,
                &oauth::Token {
                    refresh_token: format!("rt-{}", c.id),
                    access_token: format!("at-{}", c.id),
                    expires_at: now() + 3600,
                    ..oauth::Token::default()
                },
            )
            .unwrap();
        }
        // A rendered project that chose the second channel.
        let a = config.join("a");
        let out = a.join("export");
        std::fs::create_dir_all(a.join(".vodsmith")).unwrap();
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(out.join("a.mp4"), vec![1u8; 1024]).unwrap();
        std::fs::write(
            a.join(".vodsmith/last-export.json"),
            serde_json::json!({"request": {"out": out.join("a.mp4")}, "revision": 1, "at": 0})
                .to_string(),
        )
        .unwrap();
        let mut p = vodsmith_core::model::Project::new(vodsmith_core::model::ProjectSettings::new(
            vodsmith_core::time::FrameRate::new(60, 1),
            1920,
            1080,
        ));
        p.metadata.title = "A video".into();
        p.metadata.youtube_channel = Some("second".into());
        vodsmith_core::io::save(&p, &vodsmith_core::io::ProjectPaths::new(&a)).unwrap();

        // Stands in for YouTube: notes the sign-in of the first call, fails it.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (seen_tx, seen_rx) = channel();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut auth = String::new();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                        break;
                    }
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("authorization:") {
                        auth = v.trim().to_string();
                    }
                }
                let _ = seen_tx.send(auth);
                let body = r#"{"error":{"message":"no"}}"#;
                let _ = write!(
                    stream,
                    "HTTP/1.1 500 X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });

        let mut ui = YoutubeUi::default();
        ui.use_for_test(
            channels::resolve(config, None).unwrap(),
            config.join("library"),
        );
        ui.endpoints = Endpoints {
            auth: format!("{base}/auth"),
            token: format!("{base}/token"),
            upload: format!("{base}/upload/youtube/v3"),
            api: format!("{base}/youtube/v3"),
        };
        ui.held_for_test()
            .push(Held::new(a.clone(), "A #1".into(), true, now()));
        ui.held_for_test()[0].until = now() - 1;
        let mut out = YoutubeOut::default();
        ui.poll(&mut out);
        let t = Instant::now();
        while ui.running.is_some() {
            assert!(t.elapsed() < Duration::from_secs(20), "upload did not end");
            std::thread::sleep(Duration::from_millis(20));
            ui.poll(&mut out);
        }
        assert_eq!(
            seen_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            "bearer at-second",
            "the project's channel's sign-in, not the default's"
        );
    }

    /// A running upload that does not end by itself, with its cancel flag.
    fn running(ui: &mut YoutubeUi, dir: &std::path::Path) -> Arc<AtomicBool> {
        let (tx, rx) = channel();
        std::mem::forget(tx);
        let cancel = Arc::new(AtomicBool::new(false));
        ui.running = Some(Running {
            dir: dir.to_owned(),
            label: "running".into(),
            unscheduled: false,
            sent: Arc::default(),
            total: Arc::default(),
            cancel: cancel.clone(),
            rx,
        });
        cancel
    }

    #[test]
    fn a_single_click_never_starts_the_same_upload_twice() {
        let cfg = tempfile::tempdir().unwrap();
        let mut ui = YoutubeUi::default();
        ui.use_for_test(Files::in_dir(cfg.path()), cfg.path().join("library"));
        let (a, b) = (cfg.path().join("a"), cfg.path().join("b"));
        let cancel = running(&mut ui, &a);

        // Behind the running one, it waits its turn once, also when asked
        // again.
        ui.dispatch(vec![Action::Upload(b.clone())]);
        ui.dispatch(vec![Action::Upload(b.clone())]);
        assert_eq!(ui.waiting, vec![b.clone()]);

        // "Start over" and Upload in one frame: one new session, queued once.
        ui.waiting.clear();
        ui.restartable = vec![b.clone()];
        ui.dispatch(vec![
            Action::Upload(b.clone()),
            Action::StartOver(b.clone()),
        ]);
        assert_eq!(ui.waiting, vec![b.clone()]);
        assert_eq!(ui.start_over.as_ref(), Some(&b));
        assert!(ui.restartable.is_empty());

        // Cancel only flags the running upload; the queue stays.
        ui.dispatch(vec![Action::Cancel]);
        assert!(cancel.load(Ordering::Relaxed));
        assert_eq!(ui.uploads_for_test(), (Some(a.clone()), vec![b.clone()]));

        // With nothing running, the restart starts at once (it fails
        // without a sign-in, before any network) and uses its new session.
        ui.running = None;
        ui.waiting.clear();
        ui.restartable = vec![b.clone()];
        ui.dispatch(vec![
            Action::StartOver(b.clone()),
            Action::Upload(b.clone()),
        ]);
        assert_eq!(ui.uploads_for_test(), (Some(b.clone()), vec![]));
        assert!(ui.start_over.is_none(), "taken by the upload it started");
        let t = Instant::now();
        while ui.running.is_some() {
            assert!(t.elapsed() < Duration::from_secs(20), "upload did not end");
            std::thread::sleep(Duration::from_millis(20));
            ui.poll(&mut YoutubeOut::default());
        }
        assert!(ui.waiting.is_empty());
    }

    #[test]
    fn held_uploads_and_the_update_panel_follow_their_clicks() {
        let cfg = tempfile::tempdir().unwrap();
        let files = Files::in_dir(cfg.path());
        let mut ui = YoutubeUi::default();
        ui.use_for_test(files.clone(), cfg.path().join("library"));
        let a = cfg.path().join("a");

        // "Upload after reset" holds and saves it; "Don't upload" lets go.
        ui.dispatch(vec![Action::Hold(a.clone(), "A #1".into())]);
        assert_eq!(held::load(&files.held).len(), 1);
        assert!(ui.running.is_none() && ui.waiting.is_empty());
        ui.dispatch(vec![Action::Unqueue(a.clone())]);
        assert!(ui.held.is_empty());
        assert!(held::load(&files.held).is_empty());

        // "Update on YouTube…" opens the panel and closes it again; its
        // Cancel in the same frame as the button counts once.
        ui.dispatch(vec![Action::ToggleConfirm(a.clone())]);
        assert_eq!(ui.confirm, Some((a.clone(), false)));
        ui.dispatch(vec![Action::ToggleConfirm(a.clone())]);
        assert_eq!(ui.confirm, None);
        ui.dispatch(vec![
            Action::ToggleConfirm(a.clone()),
            Action::ToggleConfirm(a.clone()),
        ]);
        assert_eq!(ui.confirm, Some((a.clone(), false)));

        // Closing the window.
        ui.window = true;
        ui.dispatch(vec![Action::Close]);
        assert!(!ui.window);
    }
}
