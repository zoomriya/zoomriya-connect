//! The box's certificate authority, which versions before 0.1.5 made the
//! laptop's browsers trust. The app no longer changes what the laptop trusts:
//! its own addresses need no certificate. One added earlier stays while the
//! laptop is paired (a browser that has seen the box's own address with it
//! insists on a valid one), and goes when it is unpaired or uninstalled.
//!
//! | System | Where it was added |
//! |---|---|
//! | Linux | Chrome's and Firefox's lists in the home folder, with `certutil` |
//! | Windows | The user's own Root store. Windows asks before it goes |
//! | Mac | The login keychain, which the app cannot reach since it is sandboxed |

use std::{path::Path, process::Command};

use anyhow::{Context, Result, ensure};
use tracing::{info, warn};
use x509_parser::{certificate::X509Certificate, pem::parse_x509_pem, prelude::FromDer};

use crate::store::Store;

/// What finds it again.
#[derive(Debug, PartialEq, Eq)]
struct Authority {
    /// Its name, "ZOOMRIYA Box <name>": the nickname in the browsers' lists.
    name: String,
    /// Its serial number, hex: how Windows finds it.
    serial: String,
}

fn read(pem: &[u8]) -> Result<Authority> {
    let (_, pem) = parse_x509_pem(pem).context("not a certificate")?;
    let (_, cert) = X509Certificate::from_der(&pem.contents).context("not a certificate")?;
    let name = cert
        .subject()
        .iter_common_name()
        .next()
        .and_then(|n| n.as_str().ok())
        .context("no name")?
        .to_string();
    ensure!(name.starts_with("ZOOMRIYA Box"), "not a box's authority");
    Ok(Authority {
        name,
        serial: cert.raw_serial_as_string().replace(':', ""),
    })
}

/// Stops trusting the box's authority, if an earlier version added it. Never
/// fails: what it can't remove is logged.
pub fn remove(store: &Store) {
    let file = store.file(TRUSTED);
    let Ok(Some(pem)) = store.read_text(TRUSTED) else {
        return;
    };
    match read(pem.as_bytes()).and_then(|a| take_out(&a, &file)) {
        Ok(()) => info!("removed the box's authority"),
        Err(e) => warn!("removing the box's authority: {e:#}"),
    }
    let _ = std::fs::remove_file(&file);
}

/// In the app's folder ([`crate::store`]).
const TRUSTED: &str = "authority.pem";

fn run(cmd: &mut Command) -> Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // No console window flashing up.
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd
        .output()
        .with_context(|| format!("running {:?}", cmd.get_program()))?;
    ensure!(
        out.status.success(),
        "{:?}: {}",
        cmd.get_program(),
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(())
}

#[cfg(target_os = "macos")]
fn keychain() -> Result<std::path::PathBuf> {
    let home = std::env::var_os("HOME").context("no home folder")?;
    Ok(std::path::PathBuf::from(home).join("Library/Keychains/login.keychain-db"))
}

#[cfg(target_os = "macos")]
fn take_out(a: &Authority, file: &Path) -> Result<()> {
    let trust = run(Command::new("security")
        .arg("remove-trusted-cert")
        .arg(file));
    run(Command::new("security")
        .args(["delete-certificate", "-c", &a.name])
        .arg(keychain()?))?;
    trust
}

#[cfg(windows)]
fn take_out(a: &Authority, _: &Path) -> Result<()> {
    run(Command::new("certutil").args(["-user", "-delstore", "Root", &a.serial]))
}

/// Linux: the NSS databases in the home folder.
#[cfg(all(unix, not(target_os = "macos")))]
fn databases() -> Vec<std::path::PathBuf> {
    let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from) else {
        return Vec::new();
    };
    let mut dbs = Vec::new();
    let chrome = home.join(".pki/nssdb");
    if chrome.join("cert9.db").exists() {
        dbs.push(chrome);
    }
    for firefox in [
        ".mozilla/firefox",
        "snap/firefox/common/.mozilla/firefox",
        ".var/app/org.mozilla.firefox/.mozilla/firefox",
    ] {
        let Ok(profiles) = std::fs::read_dir(home.join(firefox)) else {
            continue;
        };
        for p in profiles.flatten() {
            if p.path().join("cert9.db").exists() {
                dbs.push(p.path());
            }
        }
    }
    dbs
}

#[cfg(all(unix, not(target_os = "macos")))]
fn which(program: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(program).is_file()))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn take_out(a: &Authority, _: &Path) -> Result<()> {
    if !which("certutil") {
        return Ok(());
    }
    for db in databases() {
        // Under its name, as often as it is there (a few times at most).
        for _ in 0..4 {
            let gone = run(Command::new("certutil")
                .args(["-D", "-n", &a.name, "-d"])
                .arg(format!("sql:{}", db.display())));
            if gone.is_err() {
                break;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_box_authority_is_found_again() {
        use rcgen::{CertificateParams, DnType, KeyPair};
        let made = |name: &str| {
            let mut p = CertificateParams::default();
            p.distinguished_name.push(DnType::CommonName, name);
            p.self_signed(&KeyPair::generate().expect("key"))
                .expect("cert")
                .pem()
        };
        let a = read(made("ZOOMRIYA Box zoomriya-7k2q").as_bytes()).expect("read");
        assert_eq!(a.name, "ZOOMRIYA Box zoomriya-7k2q");
        assert!(!a.serial.is_empty() && !a.serial.contains(':'));
        assert!(read(made("Somebody else").as_bytes()).is_err());
    }
}
