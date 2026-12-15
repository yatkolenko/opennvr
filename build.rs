#[cfg(not(feature = "hevc"))]
fn main() {}

#[cfg(feature = "hevc")]
fn main() {
    use std::{env, path::PathBuf};
    println!("cargo:rerun-if-env-changed=OPENNVR_HEVC_DIR");
    println!("cargo:rerun-if-changed=src/motion/hevc.c");
    let dir = env::var_os("OPENNVR_HEVC_DIR")
        .map(PathBuf::from)
        .expect("Set OPENNVR_HEVC_DIR after building the optional libraries in packaging/hevc");
    assert!(dir.is_absolute(), "OPENNVR_HEVC_DIR must be absolute");
    let config = dir.join("config_components.h");
    if config.is_file() {
        println!("cargo:rerun-if-changed={}", config.display());
        let flags = std::fs::read_to_string(config).expect("Cannot read decoder configuration");
        for codec in ["H264", "HEVC"] {
            let flag = format!("#define CONFIG_{codec}_DECODER 1");
            assert!(
                flags.lines().any(|line| line == flag),
                "Missing {codec} decoder. Run packaging/hevc/build.sh again"
            );
        }
    }
    let include = dir.join("include");
    let lib = dir.join("lib");
    println!("cargo:rerun-if-changed={}", include.display());
    cc::Build::new()
        .include(include)
        .file("src/motion/hevc.c")
        .std("c17")
        .compile("opennvr_hevc");
    println!("cargo:rustc-link-search=native={}", lib.display());
    for name in ["avcodec", "avutil"] {
        let path = lib.join(format!("lib{name}.a"));
        assert!(path.is_file(), "Missing static video library {name}");
        println!("cargo:rerun-if-changed={}", path.display());
        println!("cargo:rustc-link-lib=static={name}");
    }
}
