use std::env;

fn main() {
    println!("cargo:rerun-if-changed=bridge");
    println!("cargo:rerun-if-env-changed=SAKU_SKIP_BRIDGE_BUILD");
    println!("cargo:rerun-if-env-changed=SAKU_MINISIGN_PUBKEY");

    if env::var_os("CARGO_FEATURE_ZYPP").is_none() {
        return;
    }

    // Development escape hatch: allows `cargo check --features zypp` on machines
    // without libzypp-devel. A real build/link still needs the bridge.
    if env::var_os("SAKU_SKIP_BRIDGE_BUILD").is_some() {
        println!("cargo:warning=saku: skipping C++ bridge build (SAKU_SKIP_BRIDGE_BUILD is set)");
        return;
    }

    let dst = cmake::Config::new("bridge")
        .define("CMAKE_BUILD_TYPE", "Release")
        .build();

    println!(
        "cargo:rustc-link-search=native={}",
        dst.join("lib").display()
    );
    println!("cargo:rustc-link-lib=static=saku_zypp_bridge");
    println!("cargo:rustc-link-lib=dylib=zypp");
    println!("cargo:rustc-link-lib=dylib=stdc++");
}
