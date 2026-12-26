//! Prepares signed releases.
//!
//!   cargo run --example release -- new-key <private-key-file>
//!   cargo run --example release -- sign <private-key-file> <program> <output-folder>

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;
use std::{env, fs};

use anyhow::{Context, Result, bail};
use claude_link::crypto::{from_hex, hex, random_hex};
use claude_link::update::{MANIFEST, Manifest, Program, platform, sign};
use ed25519_dalek::SigningKey;

fn main() -> Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["new-key", path] => new_key(Path::new(path)),
        ["sign", key, program, output] => release(Path::new(key), Path::new(program), Path::new(output)),
        _ => bail!("Use: release new-key <private-key-file> | sign <private-key-file> <program> <output-folder>"),
    }
}

fn read_key(path: &Path) -> Result<SigningKey> {
    let text = fs::read_to_string(path).with_context(|| format!("Could not read {}", path.display()))?;
    Ok(SigningKey::from_bytes(&from_hex(text.trim()).context("That is not a private key file")?))
}

fn new_key(path: &Path) -> Result<()> {
    // create_new refuses to overwrite: losing the old key would end updates for everyone.
    let mut file = fs::File::create_new(path).with_context(|| format!("Could not create {}", path.display()))?;
    writeln!(file, "{}", random_hex::<32>())?;
    let public = hex(read_key(path)?.verifying_key().as_bytes());
    fs::write("update-key.pub", format!("{public}\n"))?;
    println!("Private key: {}\nPublic key: update-key.pub", path.display());
    Ok(())
}

fn release(key: &Path, program: &Path, output: &Path) -> Result<()> {
    let version = env!("CARGO_PKG_VERSION");
    let data = fs::read(program)?;
    let extension = program.extension().map(|end| format!(".{}", end.to_string_lossy())).unwrap_or_default();
    let file = format!("claude-link-{}{extension}", platform());
    let signature = sign(&read_key(key)?, version, &platform(), &data);
    let manifest = Manifest {
        version: version.into(),
        programs: BTreeMap::from([(platform(), Program { file: file.clone(), signature })]),
    };
    fs::create_dir_all(output)?;
    fs::write(output.join(&file), data)?;
    fs::write(output.join(MANIFEST), serde_json::to_string_pretty(&manifest)?)?;
    println!("Version {version} is ready in {}: {file} and {MANIFEST}", output.display());
    Ok(())
}
