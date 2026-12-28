//! Hooks for the headless UI tests (`ui::tests`): construction without an
//! `eframe::CreationContext` and read access to the app's state.

use super::*;

impl VodsmithApp {
    pub(in crate::ui) fn text_form_mut(&mut self) -> Option<&mut crate::ui::text_form::TextForm> {
        self.text_form.as_mut()
    }

    pub(in crate::ui) fn play_until(&self) -> Option<Ns> {
        self.play_until
    }

    pub(in crate::ui) fn playing(&self) -> bool {
        self.transport.playing
    }

    /// Test hook: what a Position event from the engine does.
    pub(in crate::ui) fn position_for_test(&mut self, p: Ns) {
        self.on_position(p);
    }

    /// Test hook: build the credit roll from `csv` as if it was picked.
    pub(in crate::ui) fn credit_roll_from_for_test(&mut self, csv: std::path::PathBuf) {
        self.outro.credit_roll_ask = Some(Some(csv));
    }

    pub(in crate::ui) fn outro_ui_mut(&mut self) -> &mut crate::ui::outro::OutroUi {
        &mut self.outro.ui
    }

    pub(in crate::ui) fn outro_busy(&self) -> bool {
        self.outro.ui.busy()
    }

    pub(in crate::ui) fn credit_roll_busy(&self) -> bool {
        self.outro.credit_roll.busy()
    }

    /// Fake audio output, no persisted layout, no environment lookups.
    pub(in crate::ui) fn for_test(ctx: &egui::Context, startup: Option<PathBuf>) -> Self {
        // Config, cache and runtime folders in a temp folder, no desktop.
        vodsmith_media::dirs::isolate_for_tests();
        // The series library is empty until a test points it at a folder.
        let mut app = Self::build(
            ctx,
            None,
            startup,
            AudioOutput::Fake,
            start::SeriesStore::Empty,
            // Never touch the user's live file.
            vodsmith_api::live::LiveFile::disabled(),
        );
        // Never read or write the user's saved track roles.
        app.media.use_in_memory_defaults();
        // Never look for updates (no network in tests).
        app.updater = crate::ui::updater::Updater::new(None);
        // A render queue of its own (tests run in parallel).
        let queue = app.render_queue.use_temp_dir_for_test();
        app.gallery.use_queue_dir_for_test(queue);
        app
    }

    /// Transcription works with a fake job instead of Whisper (UI tests).
    pub(in crate::ui) fn use_fake_transcriber(&mut self) {
        self.analysis.use_fake_transcriber();
    }

    /// Transcription is reported as not built in (UI tests).
    pub(in crate::ui) fn use_no_transcriber(&mut self) {
        self.analysis.use_no_transcriber();
    }

    pub(in crate::ui) fn remembered_roles(
        &self,
        asset: &vodsmith_core::model::Asset,
    ) -> Option<Vec<vodsmith_core::model::AudioRole>> {
        self.media.remembered_roles(asset)
    }

    /// Picks `role` for audio stream `stream` of the first recording in the
    /// open Track roles window (UI tests; the combo boxes are fiddly to click).
    pub(in crate::ui) fn pick_role(
        &mut self,
        stream: usize,
        role: vodsmith_core::model::AudioRole,
    ) {
        self.analysis.pick_role(stream, role);
    }

    pub(in crate::ui) fn track_roles_open(&self) -> bool {
        self.analysis.roles_open()
    }

    pub(in crate::ui) fn retranscribe_dialog_open(&self) -> bool {
        self.analysis.confirm_open()
    }

    /// The open project's folder (tests).
    pub(in crate::ui) fn open_dir_for_test(&self) -> Option<PathBuf> {
        self.open.as_ref().map(|o| o.doc.dir().to_path_buf())
    }

    /// Answers agent requests from the box in `dir` (tests).
    pub(in crate::ui) fn use_editor_box_for_test(&mut self, dir: PathBuf) {
        self.editor_box =
            vodsmith_api::editor::EditorBox::open(vodsmith_api::editor::Channel::at(dir));
    }

    /// Writes the live file here instead of nowhere (a temp dir in tests).
    pub(in crate::ui) fn use_live_file_for_test(&mut self, path: PathBuf) {
        self.live = vodsmith_api::live::LiveFile::at(path);
        self.publish_live();
    }

    pub(in crate::ui) fn connect_dialog_open(&self) -> bool {
        self.agent.connect_dialog_open()
    }

    /// Reads the series from this library folder (a temp dir in tests).
    pub(in crate::ui) fn use_library_for_test(&mut self, dir: PathBuf) {
        self.series_store = start::SeriesStore::Folder(dir);
        self.gallery.refresh(&self.series_store, None);
    }

    pub(in crate::ui) fn transition_inspector_open(&self) -> bool {
        self.fx_inspector.is_open()
    }

    pub(in crate::ui) fn episode_panel_open(&self) -> bool {
        self.episode.is_open()
    }

    pub(in crate::ui) fn gallery(&self) -> &gallery::Gallery {
        &self.gallery
    }

    pub(in crate::ui) fn gallery_mut(&mut self) -> &mut gallery::Gallery {
        &mut self.gallery
    }

    /// "Back to the start screen": closes the project (as opening another
    /// one does) and scans the library again.
    pub(in crate::ui) fn close_project_for_test(&mut self) {
        self.close_project();
    }

    /// What the Analysis rows show.
    pub(in crate::ui) fn analysis_view(&self) -> &crate::ui::analysis::View {
        self.analysis.view()
    }

    /// The open project's job queue.
    pub(in crate::ui) fn jobs_for_test(&self) -> Option<vodsmith_media::jobs::JobQueue> {
        self.open.as_ref().map(|o| o.jobs.clone())
    }

    /// The window was allowed to close (nothing running, or confirmed).
    pub(in crate::ui) fn quit_allowed(&self) -> bool {
        self.close.allow_quit
    }

    /// The updater, to show an installed update (UI tests).
    pub(in crate::ui) fn updater_mut(&mut self) -> &mut crate::ui::updater::Updater {
        &mut self.updater
    }

    /// The "Jobs are still running" dialog is up.
    pub(in crate::ui) fn close_dialog_open(&self) -> bool {
        self.close.is_open()
    }

    /// The Keywords window is open.
    pub(in crate::ui) fn keywords_open(&self) -> bool {
        self.keywords.is_open()
    }

    /// The Jobs window (top bar chip) is open.
    pub(in crate::ui) fn jobs_window_open(&self) -> bool {
        self.jobs_window.is_open()
    }

    /// Close episode (what Ctrl+W and the Library button do).
    /// Puts a project folder in the Recent list.
    pub(in crate::ui) fn add_recent_for_test(&mut self, dir: PathBuf) {
        self.recents.push(dir);
    }

    /// The folder picked in File > New project...
    pub(in crate::ui) fn new_project_at_for_test(&mut self, dir: PathBuf) {
        let ctx = self.episode.ctx().clone();
        self.leave_episode(&ctx, Leave::Create(dir));
    }

    /// Leaves the open episode and opens `dir` in the same call (what Recent
    /// and Switch episode do), so nothing gets to settle in between.
    pub(in crate::ui) fn open_other_for_test(&mut self, dir: PathBuf) {
        let ctx = self.episode.ctx().clone();
        self.open_other(&ctx, dir);
    }

    pub(in crate::ui) fn close_episode_for_test(&mut self) {
        self.close_episode();
    }

    pub(in crate::ui) fn shorts_ui(&self) -> &ShortsUi {
        &self.shorts
    }

    pub(in crate::ui) fn shorts_ui_mut(&mut self) -> &mut ShortsUi {
        &mut self.shorts
    }

    pub(in crate::ui) fn crop_state(&self) -> &crate::ui::crop_overlay::CropState {
        &self.preview.crop
    }

    pub(in crate::ui) fn overlay_state(&self) -> &crate::ui::overlay::OverlayState {
        &self.preview.overlay
    }

    pub(in crate::ui) fn overlay_state_mut(&mut self) -> &mut crate::ui::overlay::OverlayState {
        &mut self.preview.overlay
    }

    pub(in crate::ui) fn zoom_state(&self) -> &crate::ui::zoom::ZoomState {
        &self.preview.zoom
    }

    pub(in crate::ui) fn censor_state(&self) -> &crate::ui::censor::CensorState {
        &self.preview.censor
    }

    pub(in crate::ui) fn launched_programs(&self) -> &[crate::ui::framegrab::Launch] {
        &self.framegrab.launched
    }

    pub(in crate::ui) fn timeline_for_test_mut(&mut self) -> &mut TimelineState {
        &mut self.timeline
    }

    pub(in crate::ui) fn timeline_for_test(&self) -> &TimelineState {
        &self.timeline
    }

    pub(in crate::ui) fn project(&self) -> Option<std::sync::Arc<vodsmith_core::model::Project>> {
        self.open.as_ref().map(|o| o.doc.snapshot().clone())
    }

    pub(in crate::ui) fn shared(&self) -> Option<vodsmith_api::SharedSession> {
        self.open.as_ref().map(|o| o.doc.shared().clone())
    }

    pub(in crate::ui) fn project_dir(&self) -> Option<PathBuf> {
        self.open.as_ref().map(|o| o.doc.dir().to_path_buf())
    }

    pub(in crate::ui) fn use_sounds_path_for_test(&mut self, path: std::path::PathBuf) {
        self.sounds_path = Some(path);
    }

    pub(in crate::ui) fn toast_texts(&self) -> Vec<String> {
        self.toasts.iter().map(|t| t.text.clone()).collect()
    }

    /// Whether the engine's last report was `at`: a seek there has landed.
    pub(in crate::ui) fn engine_is_at(&self, at: Ns) -> bool {
        self.reported_position == Some(at) && self.timeline.playhead == at
    }

    pub(in crate::ui) fn set_playhead(&mut self, to: Ns) {
        self.reported_position = None;
        self.timeline.playhead = to;
        self.send(vec![Cmd::Seek {
            to,
            mode: vodsmith_engine::SeekMode::Accurate,
        }]);
    }

    pub(in crate::ui) fn select_clips(&mut self, ids: &[vodsmith_core::model::ClipId]) {
        let Some(p) = self.project() else { return };
        self.timeline.selection.clear();
        for id in ids {
            self.timeline.selection.select_clip(&p, *id, true);
        }
    }

    pub(in crate::ui) fn marks(&self) -> marks::Marks {
        self.timeline.marks
    }

    /// The Media panel's add path: probe on a worker, then the role dialog.
    pub(in crate::ui) fn add_media(&mut self, paths: Vec<PathBuf>) {
        self.media.add_paths(paths);
    }

    /// Test hook: reload the engine at the start, and the preview's
    /// "Original" label and frame counter.
    pub(in crate::ui) fn reload_engine_for_test(&self) {
        if let Some(o) = &self.open {
            o.reload_engine(Ns::ZERO);
        }
    }

    pub(in crate::ui) fn original_label_for_test(&self) -> Option<String> {
        self.open.as_ref()?.original_label(Ns::ZERO)
    }

    pub(in crate::ui) fn frame_seq_for_test(&self) -> u64 {
        self.open.as_ref().map_or(0, |o| o.engine.frame().seq())
    }

    pub(in crate::ui) fn media_idle(&self) -> bool {
        self.media.is_idle()
    }

    pub(in crate::ui) fn relink_ui(&mut self) -> &mut RelinkUi {
        &mut self.relink
    }

    pub(in crate::ui) fn settings_open(&self) -> bool {
        self.settings.is_open()
    }

    pub(in crate::ui) fn export_dialog_open(&self) -> bool {
        self.export.dialog_open()
    }

    pub(in crate::ui) fn render_queue_window_open(&self) -> bool {
        self.render_queue.window_open()
    }

    pub(in crate::ui) fn render_queue_mut(&mut self) -> &mut crate::ui::render_queue::QueueUi {
        &mut self.render_queue
    }

    pub(in crate::ui) fn youtube_mut(&mut self) -> &mut crate::ui::youtube::YoutubeUi {
        &mut self.youtube
    }

    pub(in crate::ui) fn youtube_rows(&self) -> usize {
        self.youtube.rows().len()
    }

    pub(in crate::ui) fn youtube_connected(&self) -> bool {
        self.youtube.connected()
    }

    pub(in crate::ui) fn youtube_launched(&self) -> &[String] {
        &self.youtube.launched
    }

    pub(in crate::ui) fn set_export_folder_for_test(&mut self, folder: &std::path::Path) {
        self.export.set_folder_for_test(folder);
    }

    pub(in crate::ui) fn gain_presets_window(&mut self) -> &mut GainPresetsWindow {
        &mut self.gain_presets
    }

    pub(in crate::ui) fn trim_ends_busy(&self) -> bool {
        self.trim_ends.busy()
    }

    pub(in crate::ui) fn trim_ends_card(&self) -> Option<&str> {
        self.trim_ends.card_text()
    }

    /// The open project's analysis cache.
    pub(in crate::ui) fn db_for_test(&self) -> Option<vodsmith_media::cache::CacheDb> {
        self.open.as_ref().map(|o| o.db.clone())
    }

    pub(in crate::ui) fn thumb_layout(&self) -> &ThumbLayoutEditor {
        &self.thumb_layout
    }

    pub(in crate::ui) fn assets(&mut self) -> &mut AssetsTab {
        &mut self.assets
    }

    pub(in crate::ui) fn thumbpick(&mut self) -> &mut ThumbPick {
        &mut self.thumbpick
    }

    pub(in crate::ui) fn framegrab_ui(&mut self) -> &mut FrameGrabUi {
        &mut self.framegrab
    }

    pub(in crate::ui) fn framegrab_saved(
        &self,
    ) -> Option<&vodsmith_media::framegrab::GrabbedFrame> {
        self.framegrab.saved_frame()
    }

    pub(in crate::ui) fn framegrab_dialog_error(&self) -> Option<&str> {
        self.framegrab.dialog_error()
    }
}
