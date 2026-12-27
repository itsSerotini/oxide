//! Makes a release, on the computer of who publishes it. Nothing here goes to users.
//!
//! ```text
//! oxide-pack build <oxide.exe> <oxide-setup.exe> <out.exe>   one program that installs Oxide
//! oxide-pack keygen <key file> [<public file>]               a new key, and its public half
//! oxide-pack sign <key file> <package.exe> <url> <note>      the note that announces it
//! oxide-pack check <public key> <package.exe> <note>         what the browser would say to it
//! ```

use std::io::Write;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};
use aws_lc_rs::digest;
use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair};
use oxide_setup::package::{self, Package};
use oxide_setup::release::{MAX_PACKAGE, Release, hex, this_version, unhex};

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args[..] {
        ["build", oxide, setup, out] => build(oxide, setup, out),
        ["keygen", file] => keygen(file, None),
        ["keygen", file, public] => keygen(file, Some(public)),
        ["sign", key, package, url, note] => sign(key, package, url, note),
        ["check", key, package, note] => {
            let r = Release::read(&std::fs::read(note)?, &unhex(key).context("no public key")?)?;
            ensure!(hash(package)? == (r.size, r.sha256), "the note is for another package");
            println!("Oxide {}: {} bytes from {}", r.version, r.size, r.url);
            Ok(())
        }
        _ => bail!(
            "usage: oxide-pack build <oxide.exe> <oxide-setup.exe> <out.exe> | keygen <key file> [<public file>] | sign <key file> <package.exe> <url> <note> | check <public key> <package.exe> <note>"
        ),
    }
}

fn build(oxide: &str, setup: &str, out: &str) -> Result<()> {
    let read = |p: &str| std::fs::read(p).with_context(|| p.to_string());
    let stub = read(setup)?;
    // Without it, Windows would ask for an administrator.
    ensure!(stub.windows(9).any(|w| w == b"asInvoker"), "{setup} was built without its manifest");
    let files = [
        ("oxide.exe", read(oxide)?),
        ("setup.exe", stub.clone()),
        ("LICENSE.txt", read("LICENSE.txt")?),
        ("V8.txt", read("licenses/V8.txt")?),
        ("THIRD-PARTY.txt", notices(Path::new("licenses"))?.into_bytes()),
    ];
    let mut bytes = Vec::new();
    package::write(&stub, this_version(), &files, &mut bytes)?;
    // What was written must be what comes out.
    let mut p = Package::open(std::io::Cursor::new(&bytes))?.context("nothing was packed")?;
    for (name, _) in &files {
        p.unpack(name, &mut std::io::sink())?;
    }
    std::fs::write(out, &bytes)?;
    println!("{out}: Oxide {}, {} MB", this_version(), bytes.len() >> 20);
    Ok(())
}

/// The licences of all crates the browser is built from. `ours`: the folder with the texts of
/// those that some name without bringing them. None may be left.
fn notices(ours: &Path) -> Result<String> {
    let missing = std::fs::read_to_string(ours.join("missing.txt")).context("licenses/missing.txt")?;
    let missing: Vec<[&str; 3]> = missing
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| <[&str; 3]>::try_from(l.split('|').map(str::trim).collect::<Vec<_>>()).ok())
        .collect();
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let o =
        Command::new(cargo).args(["metadata", "--format-version=1", "--locked", "--filter-platform=x86_64-pc-windows-msvc"]).output()?;
    ensure!(o.status.success(), "cargo metadata: {}", String::from_utf8_lossy(&o.stderr));
    let meta: serde_json::Value = serde_json::from_slice(&o.stdout)?;
    let mut out = String::from("Oxide is built from the following packages, under the licences given.\n");
    let mut without = Vec::new();
    for p in meta["packages"].as_array().context("no packages")? {
        // Those from here have no source: they are under LICENSE.txt.
        if p["source"].is_null() {
            continue;
        }
        let text = |k: &str| p[k].as_str().unwrap_or("-").to_string();
        out += &format!("\n{}\n{} {}\n{}\n{}\n", "=".repeat(78), text("name"), text("version"), text("repository"), text("license"));
        let manifest = text("manifest_path");
        let mut files: Vec<_> =
            std::fs::read_dir(Path::new(&manifest).parent().context("no folder")?)?.flatten().map(|f| f.path()).collect();
        files.sort();
        let before = out.len();
        for f in files {
            let name = f.file_name().unwrap_or_default().to_string_lossy().to_ascii_uppercase();
            let is = ["LICENSE", "LICENCE", "COPYING", "NOTICE", "COPYRIGHT", "UNLICENSE"].iter().any(|n| name.starts_with(n));
            if is && f.is_file() {
                out += "\n";
                out += &String::from_utf8_lossy(&std::fs::read(&f)?);
            }
        }
        if out.len() > before {
            continue;
        }
        let Some([_, file, whose]) = missing.iter().find(|m| m[0] == text("name")) else {
            without.push(text("name"));
            continue;
        };
        if *whose != "-" {
            out += &format!("\n{whose}\n");
        }
        // (That one is large, and lies beside this file.)
        match *file {
            "V8.txt" => out += "\nSee V8.txt.\n",
            file => out += &format!("\n{}", std::fs::read_to_string(ours.join(file)).context("a text of licenses/missing.txt")?),
        }
    }
    ensure!(without.is_empty(), "no text of the licence of {}: see licenses/missing.txt", without.join(", "));
    println!("licences: {} KB", out.len() >> 10);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Also of a crate that comes in later: the release would stop on it.
    #[test]
    fn every_package_comes_with_its_licence() {
        let all = notices(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../licenses")).unwrap();
        assert!(all.contains("Copyright (c) HarfBuzz developers") && all.contains("argon2"));
    }
}

fn keygen(file: &str, public: Option<&str>) -> Result<()> {
    let k = Ed25519KeyPair::generate().ok().context("no key")?;
    let secret = k.to_pkcs8().ok().context("no key")?;
    // Never over a key there is.
    let new = |file: &str| std::fs::OpenOptions::new().write(true).create_new(true).open(file).with_context(|| file.to_string());
    if let Some(public) = public {
        // First: if there is one, there is a key that browsers know already.
        writeln!(new(public)?, "{}", hex(k.public_key().as_ref()))?;
    }
    let mut f = new(file).inspect_err(|_| drop(public.map(std::fs::remove_file)))?;
    f.write_all(secret.as_ref())?;
    f.sync_all()?;
    println!("The key is in {file}. Keep it to yourself, and keep a copy: without it, no browser takes an update.");
    println!("Build Oxide with OXIDE_UPDATE_KEY={}", hex(k.public_key().as_ref()));
    Ok(())
}

fn hash(package: &str) -> Result<(u64, [u8; 32])> {
    let b = std::fs::read(package).with_context(|| package.to_string())?;
    Ok((b.len() as u64, digest::digest(&digest::SHA256, &b).as_ref().try_into()?))
}

fn sign(key: &str, package: &str, url: &str, note: &str) -> Result<()> {
    ensure!(url.starts_with("https://") && !url.contains(char::is_whitespace), "the address must be an https one");
    let key = Ed25519KeyPair::from_pkcs8(&std::fs::read(key).with_context(|| key.to_string())?).ok().context("not a key")?;
    let p = Package::open(std::fs::File::open(package)?)?.context("not a package")?;
    let (size, sha256) = hash(package)?;
    ensure!(size <= MAX_PACKAGE, "the package is too large");
    let r = Release { version: p.version, size, sha256, url: url.into() };
    let text = r.text();
    let signed = format!("{text}signature {}\n", hex(key.sign(text.as_bytes()).as_ref()));
    ensure!(Release::read(signed.as_bytes(), key.public_key().as_ref())? == r, "the note can't be read back");
    std::fs::write(note, signed)?;
    println!("{note}: Oxide {}", r.version);
    Ok(())
}
