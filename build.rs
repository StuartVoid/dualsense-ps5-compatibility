//! Builds the Opus encoder the pad's speaker needs over Bluetooth from `third-party/opus-1.5.2` (libopus, Xiph.Org,
//! BSD-3-Clause, its COPYING beside it): the float build without its DNN parts, the x86 fast paths chosen at run time.

use std::path::{Path, PathBuf};

/// The source names a `*_sources.mk` lists under `var` (`VAR = \ a.c \ b.c`).
fn listed(root: &Path, mk: &str, var: &str) -> Vec<PathBuf> {
    let text = std::fs::read_to_string(root.join(mk)).unwrap_or_else(|e| panic!("libopus: {mk}: {e}"));
    let mut out = Vec::new();
    let mut inside = false;
    for line in text.lines() {
        let line = line.trim();
        let rest = if inside {
            line
        } else if let Some(rest) = line.strip_prefix(var).map(str::trim_start).and_then(|r| r.strip_prefix('=')) {
            rest
        } else {
            continue;
        };
        out.extend(rest.split_whitespace().filter(|w| *w != "\\").map(|w| root.join(w)));
        inside = line.ends_with('\\');
    }
    out
}

fn main() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("third-party").join("opus-1.5.2");
    println!("cargo:rerun-if-changed={}", root.display());
    let x86 = std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("x86_64");
    let msvc = std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");

    let mut common = Vec::new();
    for (mk, var) in [
        ("celt_sources.mk", "CELT_SOURCES"),
        ("silk_sources.mk", "SILK_SOURCES"),
        ("silk_sources.mk", "SILK_SOURCES_FLOAT"),
        ("opus_sources.mk", "OPUS_SOURCES"),
        ("opus_sources.mk", "OPUS_SOURCES_FLOAT"),
    ] {
        common.extend(listed(&root, mk, var));
    }
    let (mut sse41, mut avx2) = (Vec::new(), Vec::new());
    if x86 {
        for (mk, var) in [
            ("celt_sources.mk", "CELT_SOURCES_X86_RTCD"),
            ("celt_sources.mk", "CELT_SOURCES_SSE"),
            ("celt_sources.mk", "CELT_SOURCES_SSE2"),
            ("silk_sources.mk", "SILK_SOURCES_X86_RTCD"),
        ] {
            common.extend(listed(&root, mk, var));
        }
        sse41.extend(listed(&root, "celt_sources.mk", "CELT_SOURCES_SSE4_1"));
        sse41.extend(listed(&root, "silk_sources.mk", "SILK_SOURCES_SSE4_1"));
        avx2.extend(listed(&root, "celt_sources.mk", "CELT_SOURCES_AVX2"));
        avx2.extend(listed(&root, "silk_sources.mk", "SILK_SOURCES_AVX2"));
        avx2.extend(listed(&root, "silk_sources.mk", "SILK_SOURCES_FLOAT_AVX2"));
    }
    let setup = |b: &mut cc::Build| {
        b.include(root.join("include"))
            .include(&root)
            .include(root.join("celt"))
            .include(root.join("silk"))
            .include(root.join("silk").join("float"))
            .include(root.join("src"))
            .define("OPUS_BUILD", None)
            .define("USE_ALLOCA", None)
            .define("HAVE_LRINTF", None)
            .define("HAVE_LRINT", None)
            .warnings(false)
            .opt_level(2);
        if x86 {
            for flag in [
                "OPUS_HAVE_RTCD",
                "CPU_INFO_BY_C",
                "OPUS_X86_MAY_HAVE_SSE",
                "OPUS_X86_MAY_HAVE_SSE2",
                "OPUS_X86_PRESUME_SSE",
                "OPUS_X86_PRESUME_SSE2",
                "OPUS_X86_MAY_HAVE_SSE4_1",
                "OPUS_X86_MAY_HAVE_AVX2",
            ] {
                b.define(flag, None);
            }
        }
    };
    if !sse41.is_empty() {
        let mut b = cc::Build::new();
        setup(&mut b);
        if msvc && !b.get_compiler().is_like_clang_cl() {
            common.extend(sse41);
        } else {
            b.flag("-msse4.1").files(&sse41).compile("opus_sse41");
        }
    }
    if !avx2.is_empty() {
        let mut b = cc::Build::new();
        setup(&mut b);
        if msvc {
            b.flag("/arch:AVX2");
        } else {
            b.flag("-mavx2").flag("-mfma").flag("-mavx");
        }
        b.files(&avx2).compile("opus_avx2");
    }
    let mut b = cc::Build::new();
    setup(&mut b);
    b.files(&common).compile("opus");
}
