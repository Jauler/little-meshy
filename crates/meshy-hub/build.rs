//! Tells the hub where its web page is. The page is built separately, with `./dev web`, so
//! that working on the Rust code doesn't need Node.js.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::{env, fs, io};

const FILES: [&str; 5] = [
    "index.html",
    "app.js",
    "app.css",
    "geist.woff2",
    "geist-mono.woff2",
];

fn main() -> io::Result<()> {
    // Not with env!, which remembers the checkout that compiled this first
    let crate_folder = env::var_os("CARGO_MANIFEST_DIR").ok_or(io::ErrorKind::NotFound)?;
    let built = Path::new(&crate_folder).join("web/dist");
    println!("cargo::rerun-if-changed={}", built.display());
    let folder = if built.join("index.html").exists() {
        built
    } else {
        placeholder()?
    };
    let mut version = DefaultHasher::new();
    for file in FILES {
        fs::read(folder.join(file))?.hash(&mut version);
    }
    println!("cargo::rustc-env=WEB={}", folder.display());
    println!("cargo::rustc-env=WEB_VERSION={:016x}", version.finish());
    Ok(())
}

fn placeholder() -> io::Result<PathBuf> {
    let out = env::var_os("OUT_DIR").ok_or(io::ErrorKind::NotFound)?;
    let folder = PathBuf::from(out).join("web");
    fs::create_dir_all(&folder)?;
    for file in FILES {
        fs::write(folder.join(file), "")?;
    }
    let text = "This hub was built without its web page. Run ./dev web first.\n";
    fs::write(folder.join("index.html"), text)?;
    Ok(folder)
}
