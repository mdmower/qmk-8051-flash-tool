// SPDX-License-Identifier: GPL-3.0-or-later

fn main() {
    // Embed assets/icon.ico in the Windows executable so Explorer shows it. embed-resource is
    // a no-op on non-Windows targets. Because it does not emit rerun-if-changed directives, we
    // print them here; otherwise Cargo reruns build.rs whenever any file in the package changes.
    println!("cargo:rerun-if-changed=assets/icon.rc");
    println!("cargo:rerun-if-changed=assets/icon.ico");
    embed_resource::compile("assets/icon.rc", embed_resource::NONE)
        .manifest_optional()
        .unwrap();
}
