use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .unwrap_or_else(|err| panic!("failed to read {}: {err}", dir.display()))
        .collect::<Result<_, _>>()
        .unwrap_or_else(|err| panic!("failed to iterate {}: {err}", dir.display()));
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let name = entry.file_name();
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        let path = entry.path();
        if entry
            .file_type()
            .unwrap_or_else(|err| panic!("failed to stat {}: {err}", path.display()))
            .is_dir()
        {
            collect_files(&path, out);
        } else {
            out.push(path);
        }
    }
}

/// Fonts and locale tables, included by absolute path because `nsh` builds the crate from a copy.
fn write_ui_assets(source_root: &Path, out_dir: &Path) {
    let by_ext = |dir: &str, ext: &str| {
        let dir = source_root.join(dir);
        println!("cargo::rerun-if-changed={}", dir.display());
        let mut files = Vec::new();
        collect_files(&dir, &mut files);
        files.retain(|f| f.extension().is_some_and(|e| e == ext));
        files
    };
    let mut out = String::from("pub const FONTS: &[&[u8]] = &[\n");
    for file in by_ext("brand/fonts", "woff2") {
        let abs = fs::canonicalize(&file).expect("canonical font path");
        writeln!(out, "    ::core::include_bytes!({:?}),", abs.display()).unwrap();
    }
    out.push_str("];\n\npub const LOCALES: &[(&str, &str)] = &[\n");
    for file in by_ext("locales", "json") {
        let abs = fs::canonicalize(&file).expect("canonical locale path");
        let locale = file
            .file_stem()
            .expect("locale file name")
            .to_string_lossy();
        writeln!(
            out,
            "    ({locale:?}, ::core::include_str!({:?})),",
            abs.display()
        )
        .unwrap();
    }
    out.push_str("];\n");
    fs::write(out_dir.join("ui_assets.rs"), out).expect("failed to write ui_assets.rs");
}

fn main() {
    let manifest_dir =
        PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR must be set"));
    let source_root = fs::read_to_string(manifest_dir.join("nsh-source-dir"))
        .map(|s| PathBuf::from(s.trim()))
        .unwrap_or(manifest_dir);
    let identity = source_root.join("nsh.json");
    println!("cargo:rerun-if-changed={}", identity.display());
    let app: serde_json::Value =
        serde_json::from_slice(&fs::read(identity).expect("read Boki identity"))
            .expect("parse nsh.json");
    println!(
        "cargo:rustc-env=BOKI_APP_ID={}",
        app["id"].as_str().expect("nsh.json id")
    );
    println!(
        "cargo:rustc-env=BOKI_APP_VERSION={}",
        app["version"].as_str().expect("nsh.json version")
    );
    for key in ["BYOK_UPDATE_FEED_URL", "BYOK_UPDATE_PUBLIC_KEY"] {
        println!("cargo:rerun-if-env-changed={key}");
    }
    match (
        env::var("BYOK_UPDATE_FEED_URL").ok(),
        env::var("BYOK_UPDATE_PUBLIC_KEY").ok(),
    ) {
        (None, None) => {}
        (Some(url), Some(key)) => {
            let feed = url::Url::parse(&url).expect("invalid application update feed");
            assert!(
                feed.scheme() == "https"
                    && feed.username().is_empty()
                    && feed.password().is_none()
                    && feed.query().is_none()
                    && feed.fragment().is_none()
                    && feed.path().ends_with("/latest.json")
                    && !key.trim().is_empty()
                    && !key.contains(['\n', '\r']),
                "invalid update configuration"
            );
            println!("cargo:rustc-env=BOKI_FEED={feed}");
            println!("cargo:rustc-env=BOKI_FEED_KEY={key}");
        }
        _ => panic!("BYOK_UPDATE_FEED_URL and BYOK_UPDATE_PUBLIC_KEY must be supplied together"),
    }
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR must be set"));
    write_ui_assets(&source_root, &out_dir);
    // `nsh` looks for the images of a crate only when it has an `assets` directory: without it
    // `nsh run` and `nsh package` leave them out and say nothing.
    let assets = source_root.join("assets");
    write_images(&assets, &out_dir, "boki", "corgi");
    write_images(&assets, &out_dir, "bots", "bot");
}

fn write_images(source_root: &Path, out_dir: &Path, folder: &str, key: &str) {
    let product_dir = source_root.join("brand").join(folder).join("product");
    assert!(
        product_dir.is_dir(),
        "missing brand product assets directory: {}",
        product_dir.display()
    );
    println!("cargo::rerun-if-changed={}", product_dir.display());

    let mut files = Vec::new();
    collect_files(&product_dir, &mut files);
    assert!(
        !files.is_empty(),
        "no files found under {}",
        product_dir.display()
    );

    let pkg = env::var("CARGO_PKG_NAME").expect("CARGO_PKG_NAME must be set");
    let mut out = String::new();
    let table = key.to_uppercase();

    let mut asset_entries = Vec::new();
    let mut match_arms = Vec::new();
    for file in &files {
        let rel = file
            .strip_prefix(source_root)
            .expect("asset file must live under source_root")
            .components()
            .map(|part| part.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        let abs = fs::canonicalize(file)
            .unwrap_or_else(|err| panic!("failed to canonicalize {}: {err}", file.display()));
        let abs_str = abs.to_str().expect("asset path must be valid UTF-8");
        let uri = format!("asset:/@{pkg}/{rel}");
        writeln!(out, "const _: &[u8] = ::core::include_bytes!({abs_str:?});").unwrap();
        asset_entries.push(format!(
            "    ::nsh_core::element::AssetFile {{\n\
             \x20       uri: {uri:?},\n\
             \x20       source: ::nsh_core::__asset_source!({abs_str:?}),\n\
             \x20       kind: ::nsh_core::element::AssetKind::Image,\n\
             \x20   }},"
        ));
        match_arms.push(format!(
            "        {rel:?} => Some(::nsh_core::element::ImageAsset {{\n\
             \x20           url: {uri:?},\n\
             \x20           size: ::nsh_core::geometry::size(\n\
             \x20               ::nsh_core::geometry::Points(128.0),\n\
             \x20               ::nsh_core::geometry::Points(128.0),\n\
             \x20           ),\n\
             \x20           scales: &[],\n\
             \x20       }}),"
        ));
    }

    writeln!(out, "/// Bundled images from brand/{folder}/product.").unwrap();
    writeln!(
        out,
        "pub const {table}_ASSETS: &[::nsh_core::element::AssetFile] = &["
    )
    .unwrap();
    for entry in asset_entries {
        out.push_str(&entry);
        out.push('\n');
    }
    out.push_str("];\n\n");
    writeln!(out, "/// Resolves a bundled image by repository path.").unwrap();
    writeln!(out, "pub fn {key}_image_asset(repo_rel_path: &str) -> Option<::nsh_core::element::ImageAsset> {{").unwrap();
    out.push_str("    match repo_rel_path {\n");
    for arm in match_arms {
        out.push_str(&arm);
        out.push('\n');
    }
    out.push_str("        _ => None,\n    }\n}\n");

    fs::write(out_dir.join(format!("{key}_assets.rs")), out).expect("write image assets");
}
