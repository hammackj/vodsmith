//! `vodsmith settings [--fps F] [--size WxH] [--proxy-codec C]`: show or change
//! the project's frame rate, output size (decision Q9) and proxy codec.
//!
//! Without flags it prints them. With flags it runs `SetProjectSettings`
//! (marking the settings as chosen by the user, so adding recordings no longer
//! replaces them). The fps can only change while the timeline has no clips or
//! markers; the size can change any time.

use anyhow::Result;
use clap::Args;
use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::ProxyCodec;
use vodsmith_core::time::FrameRate;

use super::{Common, WriteOpts, execute, parse_fps, parse_size, print_json, snapshot};

#[derive(Args)]
pub struct SettingsArgs {
    /// New frame rate, 1 to 240: `60`, `30000/1001` or `59.94`.
    #[arg(long, value_parser = parse_fps, allow_hyphen_values = true)]
    pub fps: Option<FrameRate>,
    /// New resolution, e.g. `2560x1440`.
    #[arg(long, value_parser = parse_size, allow_hyphen_values = true)]
    pub size: Option<(u32, u32)>,
    /// Codec of the video proxies built from now on: `h264` (default,
    /// small) or `mjpeg` (large, all-intra). Existing proxies are kept; run
    /// `vodsmith proxies --rebuild` to convert them.
    #[arg(long, value_parser = clap::value_parser!(ProxyCodec))]
    pub proxy_codec: Option<ProxyCodec>,
    #[command(flatten)]
    pub write: WriteOpts,
}

#[derive(serde::Serialize)]
struct SettingsOut {
    fps: super::output::RateOut,
    width: u32,
    height: u32,
    /// True once the user chose them; false while the first recording added
    /// may still set them.
    explicit: bool,
    proxy_codec: ProxyCodec,
}

pub fn run(args: SettingsArgs, common: &Common) -> Result<()> {
    if args.fps.is_none() && args.size.is_none() && args.proxy_codec.is_none() {
        if args.write.agent || args.write.expected_revision.is_some() {
            return Err(super::bad_request(
                "--agent and --expected-revision only apply when changing settings (--fps, --size, --proxy-codec)",
            ));
        }
        return show(common);
    }
    execute(common, &args.write, |_| {
        Ok(EditCommand::SetProjectSettings {
            fps: args.fps,
            width: args.size.map(|s| s.0),
            height: args.size.map(|s| s.1),
            explicit: None,
            proxy_codec: args.proxy_codec,
        })
    })
}

fn show(common: &Common) -> Result<()> {
    let v = snapshot(common)?;
    let s = &v.project.settings;
    let out = SettingsOut {
        fps: s.fps.into(),
        width: s.width,
        height: s.height,
        explicit: s.explicit,
        proxy_codec: s.proxy_codec,
    };
    if common.json {
        return print_json(&out);
    }
    println!(
        "{}x{} at {}/{} fps ({})",
        out.width,
        out.height,
        s.fps.num,
        s.fps.den,
        if out.explicit {
            "set by you"
        } else if !v.project.clips.is_empty() {
            "from the first recording; adding to an empty timeline resets them"
        } else {
            "default: the first recording added sets it"
        }
    );
    println!("proxy codec: {}", out.proxy_codec.name());
    Ok(())
}
