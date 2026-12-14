//! `vodsmith update [--check] [--json]`: update the AppImage to the newest
//! release (GitHub), or with `--check` only say whether there is one.
//!
//! A `transcribe-cuda` build takes the release's `-cuda` AppImage, any
//! other the plain one.
//!
//! Only the AppImage updates itself (`vodsmith_api::update`); any other
//! build says so and succeeds: its updates come from whoever built or
//! packaged it.

use anyhow::Result;
use clap::Args;
use indicatif::{ProgressBar, ProgressDrawTarget, ProgressStyle};
use serde::Serialize;
use vodsmith_api::update::{self, CURRENT_VERSION};

use super::{Common, print_json};
use crate::ui::updater::FLAVOR;

#[derive(Args)]
pub struct UpdateArgs {
    /// Only check for a newer release; install nothing.
    #[arg(long)]
    pub check: bool,
}

/// What `update` found and did.
#[derive(Serialize)]
struct UpdateOut {
    /// `not_appimage`, `up_to_date`, `available` (`--check`) or
    /// `installed`.
    status: &'static str,
    current: &'static str,
    /// Which AppImage this build takes: `cpu` or `cuda`.
    flavor: update::Flavor,
    /// The newest release's version, when GitHub was asked.
    #[serde(skip_serializing_if = "Option::is_none")]
    latest: Option<String>,
    /// The AppImage that is (or would be) replaced.
    #[serde(skip_serializing_if = "Option::is_none")]
    appimage: Option<String>,
    /// The release page of the update.
    #[serde(skip_serializing_if = "Option::is_none")]
    notes_url: Option<String>,
    message: String,
}

pub fn run(args: UpdateArgs, common: &Common) -> Result<()> {
    let out = match update::appimage_path() {
        None => UpdateOut {
            status: "not_appimage",
            current: CURRENT_VERSION,
            flavor: FLAVOR,
            latest: None,
            appimage: None,
            notes_url: None,
            message: format!(
                "VODsmith {CURRENT_VERSION} is not running as an AppImage; its updates come \
                 from whoever built or packaged it"
            ),
        },
        Some(appimage) => {
            let http = update::http()?;
            let release = update::latest_release(&http)?;
            let latest = update::Version::parse(&release.tag_name).map(|v| v.to_string());
            let shown = Some(appimage.display().to_string());
            match update::decide(&release, CURRENT_VERSION, FLAVOR)? {
                None => UpdateOut {
                    status: "up_to_date",
                    current: CURRENT_VERSION,
                    flavor: FLAVOR,
                    latest,
                    appimage: shown,
                    notes_url: None,
                    message: format!("VODsmith {CURRENT_VERSION} is up to date"),
                },
                Some(u) if args.check => UpdateOut {
                    status: "available",
                    current: CURRENT_VERSION,
                    flavor: FLAVOR,
                    latest,
                    appimage: shown,
                    notes_url: Some(u.notes_url.clone()),
                    message: format!(
                        "VODsmith {} is available (this is {CURRENT_VERSION}); \
                         run `vodsmith update` to install it",
                        u.version
                    ),
                },
                Some(u) => {
                    let bar = ProgressBar::new(u.appimage.size.max(1)).with_style(
                        ProgressStyle::with_template("{prefix} {bar:30} {percent:>3}%")
                            .expect("valid template")
                            .progress_chars("=> "),
                    );
                    bar.set_prefix(format!("VODsmith {}", u.version));
                    if common.json {
                        bar.set_draw_target(ProgressDrawTarget::hidden());
                    }
                    update::download_and_install(&http, &u, &appimage, &|done, total| {
                        if total > 0 {
                            bar.set_length(total);
                        }
                        bar.set_position(done);
                    })?;
                    bar.finish_and_clear();
                    UpdateOut {
                        status: "installed",
                        current: CURRENT_VERSION,
                        flavor: FLAVOR,
                        latest,
                        appimage: shown,
                        notes_url: Some(u.notes_url.clone()),
                        message: format!(
                            "VODsmith {} is installed; it runs the next time VODsmith starts",
                            u.version
                        ),
                    }
                }
            }
        }
    };
    if common.json {
        return print_json(&out);
    }
    println!("{}", out.message);
    if let Some(url) = &out.notes_url {
        println!("release notes: {url}");
    }
    Ok(())
}
