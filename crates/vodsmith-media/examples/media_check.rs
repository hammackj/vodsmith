//! Manual check on a real recording:
//! `cargo run --release -p vodsmith-media --example media_check -- FILE [PROXY_OUTDIR]`
//! Probes, times the asset key, and (with an out dir) proxies and builds peaks.

use std::path::Path;
use std::time::Instant;

use vodsmith_media::{cache, probe, proxy, roles, waveform};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let file = args.next().ok_or("usage: media_check FILE [OUTDIR]")?;
    let file = Path::new(&file);

    let t = Instant::now();
    let p = probe::probe(file)?;
    println!("probe: {:?}\n{p:#?}", t.elapsed());
    println!(
        "suggested roles: {:?}",
        roles::RoleDefaults::in_memory().suggest(&p)
    );

    let t = Instant::now();
    let key = cache::asset_key(file)?;
    println!("asset key {key} in {:?}", t.elapsed());

    if let Some(out) = args.next() {
        let dir = Path::new(&out).join(&key);
        let t = Instant::now();
        let r = proxy::generate_proxy(file, &dir, &|| false, &|_| {})?;
        println!(
            "proxy: {:.1}s media in {:.1}s = {:.2}x real time, decoders {:?}",
            r.media_seconds,
            r.seconds,
            r.speed(),
            r.decoders
        );
        for s in 0..r.audio_streams as u32 {
            let t = Instant::now();
            let l = waveform::compute_peaks(&proxy::audio_path(&dir, s), &|| false, &|_| {})?;
            println!(
                "stream {s} peaks: {:?}, {} base bins",
                t.elapsed(),
                l[0].bins.len()
            );
        }
        println!("total {:?}", t.elapsed());
    }
    Ok(())
}
