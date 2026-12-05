use std::{env, path::PathBuf, process::Command};

fn main() {
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    for f in ["gv_surface.h", "gv_host.c", "gpui_window_plugin.c"] {
        println!("cargo:rerun-if-changed=csrc/{f}");
    }

    let libvlc = pkg_config::probe_library("libvlc").expect("libvlc (pacman -S libvlc)");
    let plugin = pkg_config::probe_library("vlc-plugin").expect("vlc-plugin headers");
    let wayland = pkg_config::probe_library("wayland-client").expect("wayland-client");

    // wp_viewporter client bindings.
    let protocols = pkg_config::get_variable("wayland-protocols", "pkgdatadir")
        .expect("wayland-protocols");
    let xml = format!("{protocols}/stable/viewporter/viewporter.xml");
    let header = out.join("viewporter-client-protocol.h");
    let code = out.join("viewporter-protocol.c");
    for (mode, dst) in [("client-header", &header), ("private-code", &code)] {
        let ok = Command::new("wayland-scanner")
            .args([mode, &xml])
            .arg(dst)
            .status()
            .expect("wayland-scanner")
            .success();
        assert!(ok, "wayland-scanner {mode} failed");
    }

    // Host shim, linked into the binary.
    let mut host = cc::Build::new();
    host.file("csrc/gv_host.c").file(&code).include(&out).include("csrc");
    for lib in [&libvlc, &plugin, &wayland] {
        host.includes(&lib.include_paths);
    }
    host.define("__PLUGIN__", None).warnings(false).compile("gv_host");

    // The VLC window-provider plugin, loaded by libvlc via VLC_PLUGIN_PATH.
    let plugin_dir = out.join("vlc-plugins");
    std::fs::create_dir_all(&plugin_dir).unwrap();
    let mut cmd = cc::Build::new().get_compiler().to_command();
    cmd.args(["-shared", "-fPIC", "-O2", "-std=gnu11", "-Icsrc"])
        .args(["-D__PLUGIN__", "-D_FILE_OFFSET_BITS=64", "-D_REENTRANT"]);
    for inc in &plugin.include_paths {
        cmd.arg(format!("-I{}", inc.display()));
    }
    cmd.arg("csrc/gpui_window_plugin.c")
        .arg("-o")
        .arg(plugin_dir.join("libgpui_window_plugin.so"))
        .arg("-lvlccore");
    assert!(cmd.status().expect("cc").success(), "building VLC plugin failed");

    println!("cargo:rustc-env=GPUI_VLC_BUILT_PLUGIN_DIR={}", plugin_dir.display());
    println!("cargo:rustc-link-lib=vlccore");
}
