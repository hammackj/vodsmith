//! Exports `gst_task_get_state` from the test executables, so the
//! `unload_race` test's interposer is what GStreamer plugins call.
//! Harmless for test binaries that do not define it.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-link-arg-tests=-Wl,--export-dynamic-symbol=gst_task_get_state");
}
