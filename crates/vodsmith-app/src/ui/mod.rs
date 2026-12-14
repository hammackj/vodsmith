//! The egui editor: session wiring (`app`), and the panel modules in
//! `panels/`: preview and transport (`center`), timeline (`timeline`), media
//! and jobs (`left`), agent and transcript (`right`).

mod agent;
mod analysis;
mod analysis_settings;
mod app;
mod assets_tab;
mod bookends;
mod censor;
mod clip_audio;
mod credit_roll;
mod crop_overlay;
mod cuts;
mod date_picker;
mod duck_sync;
mod edit_ops;
mod effects;
mod episode;
mod export;
pub mod fonts;
mod framegrab;
mod gain;
mod gain_presets;
mod gallery;
mod jobs_panel;
mod keymap;
mod keywords;
mod logs;
mod media;
mod meter;
pub(crate) mod objects;
mod outro;
pub(crate) mod overlay;
mod panels;
mod proxy_upgrade;
mod quit;
mod relink;
mod render_queue;
mod series_dialog;
mod session;
mod settings;
mod shorts;
mod speed;
mod start;
mod stats;
#[cfg(test)]
mod tests;
mod text_form;
mod textures;
pub mod theme;
mod thumb_episode;
mod thumb_layout;
mod thumbpick;
mod timeline;
mod title_edit;
mod topbar;
mod transcript;
mod transition_inspector;
mod trim_ends;
pub(crate) mod updater;
mod widgets;
mod youtube;
mod zoom;

/// A `VODSMITH_DEV_*` debug hook's value. The hooks script edits, inject
/// pointer events and write screenshots without the user, so they exist
/// only in debug builds and builds with the `dev-hooks` feature; in a
/// release build every hook reads as unset.
pub(crate) fn dev_var(name: &str) -> Option<String> {
    if !cfg!(any(debug_assertions, feature = "dev-hooks")) {
        return None;
    }
    std::env::var(name).ok()
}

/// Whether the debug hook `name` is set (see [`dev_var`]).
pub(crate) fn dev_flag(name: &str) -> bool {
    dev_var(name).is_some()
}

/// Opens the editor window and blocks until it closes.
/// `project`: open this project at startup (`-p`, else, in a build with the
/// debug hooks, `VODSMITH_DEV_PROJECT`).
pub fn run(project: Option<std::path::PathBuf>) -> anyhow::Result<()> {
    // GES first, on this thread: `gst::init` on a worker (a probe) racing
    // `ges::init` on the engine thread can deadlock (lock-order inversion
    // inside GStreamer's plugin loading).
    if let Err(e) = vodsmith_engine::init() {
        tracing::warn!("cannot initialise GStreamer: {e}");
    }
    // Before eframe reads its window state from the data folder: move the
    // pre-rename `~/.local/share/cutline` (and config) over once.
    vodsmith_media::dirs::migrate_legacy();
    // Debug: `VODSMITH_DEV_WINDOW=WxH` opens at that inner size.
    let size = dev_var("VODSMITH_DEV_WINDOW")
        .and_then(|v| {
            let (w, h) = v.split_once('x')?;
            Some([w.trim().parse().ok()?, h.trim().parse().ok()?])
        })
        .unwrap_or([1440.0, 900.0]);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("VODsmith")
            .with_app_id("vodsmith")
            .with_icon(app_icon())
            .with_inner_size(size)
            .with_min_inner_size([960.0, 600.0]),
        renderer: eframe::Renderer::Wgpu,
        event_loop_builder: use_x11(
            std::env::var_os("WAYLAND_DISPLAY").is_some(),
            std::env::var_os("DISPLAY").is_some(),
            std::env::var("VODSMITH_WAYLAND").is_ok_and(|v| v == "1"),
        )
        .then(|| -> eframe::EventLoopBuilderHook {
            Box::new(|b| {
                use winit::platform::x11::EventLoopBuilderExtX11;
                b.with_x11();
            })
        }),
        ..Default::default()
    };
    eframe::run_native(
        "vodsmith",
        options,
        Box::new(|cc| Ok(Box::new(app::VodsmithApp::new(cc, project)))),
    )
    .map_err(|e| anyhow::anyhow!("editor failed: {e}"))?;
    // The window closed (and the app with its project lock is gone): the
    // update notice's Restart starts the new AppImage now.
    updater::restart_if_requested();
    Ok(())
}

/// Whether the window should go through XWayland. winit 0.30 delivers
/// dropped files only on X11 (not Wayland), so on a Wayland session the
/// editor asks for X11 when XWayland is there (`DISPLAY` set), unless
/// `VODSMITH_WAYLAND=1` keeps it native (and without file drops).
fn use_x11(wayland: bool, x_display: bool, force_wayland: bool) -> bool {
    wayland && x_display && !force_wayland
}

/// The window icon, rendered from `assets/icon/vodsmith.svg`. On Wayland the
/// compositor takes the icon from the installed `vodsmith.desktop` (matched by
/// app id) instead; `scripts/install-desktop.sh` installs both.
fn app_icon() -> egui::IconData {
    eframe::icon_data::from_png_bytes(include_bytes!("../../assets/icon/vodsmith-256.png"))
        .expect("bundled icon is a valid PNG")
}

#[cfg(test)]
mod icon_tests {
    #[test]
    fn x11_only_on_wayland_with_xwayland_and_not_forced_native() {
        use super::use_x11;
        assert!(use_x11(true, true, false));
        assert!(!use_x11(true, true, true), "VODSMITH_WAYLAND=1");
        assert!(!use_x11(true, false, false), "no XWayland");
        assert!(!use_x11(false, true, false), "already X11");
    }

    #[test]
    fn bundled_icon_decodes() {
        let icon = super::app_icon();
        assert_eq!((icon.width, icon.height), (256, 256));
    }
}
