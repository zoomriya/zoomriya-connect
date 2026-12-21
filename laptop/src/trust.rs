//! The box's certificate authority, trusted on this laptop, so the box's
//! own addresses (`https://<name>.local:7443`, its home address) open
//! without a warning in the laptop's browsers, not only `zoomriya.localhost`.
//!
//! The app takes the authority from the box itself, over the link pinned at
//! pairing (Box Desktop serves it at [`AUTHORITY_PATH`], on every box), and adds it only if it
//! can vouch for nothing but `.local` names and home network addresses: a copy
//! of its key could never fake a site on the internet. It is added once per
//! authority, and removed when the laptop forgets the box or the app is
//! uninstalled.
//!
//! | System | Where | What the person sees |
//! |---|---|---|
//! | Linux | Each NSS database in the home folder: Chrome's and Chromium's (`~/.pki/nssdb`), every Firefox profile (also the Snap and Flatpak ones), with `certutil` (`libnss3-tools`, `nss-tools`) | Nothing |
//! | Windows | The user's own Root store (`certutil -user`), which Edge, Chrome and Firefox read | Windows asks once, to add and to remove |
//! | Mac | The login keychain, trusted for TLS (`security add-trusted-cert`), which Safari, Chrome and Firefox read | macOS asks for the password or Touch ID |

use std::{net::IpAddr, path::Path, process::Command};

use anyhow::{Context, Result, bail, ensure};
use http_body_util::{BodyExt, Empty};
use hyper::{Request, body::Bytes};
use hyper_util::rt::TokioIo;
use tracing::{info, warn};
use x509_parser::{
    certificate::X509Certificate,
    extensions::{GeneralName, ParsedExtension},
    pem::parse_x509_pem,
    prelude::FromDer,
};

use crate::{serve::Upstream, store::Store};

/// Where Box Desktop serves the box's authority (zoomriya-os,
/// `box-desktop/src/certs.go`); the gateway serves it there too, on port 80.
pub const AUTHORITY_PATH: &str = "/zoomriya-box.crt";

/// The largest authority the app reads.
const MAX: usize = 16 * 1024;

/// A checked authority.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Authority {
    /// The certificate, PEM.
    pub pem: String,
    /// Its name, "ZOOMRIYA Box <name>": the nickname in the browsers' lists.
    pub name: String,
    /// Its serial number, hex: how Windows finds it again.
    pub serial: String,
}

/// Fetches the authority from the box, over the link.
pub async fn fetch(upstream: &impl Upstream) -> Result<Authority> {
    let io = upstream.open("desktop").await?;
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(io)).await?;
    tokio::spawn(conn);
    let req = Request::get(AUTHORITY_PATH)
        .header(
            hyper::header::HOST,
            format!("{}:{}", crate::serve::DESKTOP_HOST, crate::serve::PORT),
        )
        .body(Empty::<Bytes>::new())?;
    let resp = sender.send_request(req).await?;
    ensure!(
        resp.status().is_success(),
        "the box answered {}",
        resp.status()
    );
    let body = http_body_util::Limited::new(resp.into_body(), MAX)
        .collect()
        .await
        .map_err(|e| anyhow::anyhow!("reading the authority: {e}"))?
        .to_bytes();
    check(&body)
}

/// Reads the authority (PEM or DER) and checks that it is one a box makes:
/// an authority, signed by itself, that may vouch only for `.local` names and
/// home network addresses.
pub fn check(data: &[u8]) -> Result<Authority> {
    let der = match parse_x509_pem(data) {
        Ok((_, pem)) if pem.label == "CERTIFICATE" => pem.contents,
        _ => data.to_vec(),
    };
    let (_, cert) = X509Certificate::from_der(&der).context("not a certificate")?;
    ensure!(cert.is_ca(), "not an authority");
    ensure!(cert.subject() == cert.issuer(), "not signed by itself");
    let constraints = cert
        .extensions()
        .iter()
        .find_map(|e| match e.parsed_extension() {
            ParsedExtension::NameConstraints(n) => Some((e.critical, n)),
            _ => None,
        })
        .context("may vouch for any site")?;
    ensure!(constraints.0, "its limits are optional");
    let permitted = constraints
        .1
        .permitted_subtrees
        .as_deref()
        .unwrap_or_default();
    ensure!(!permitted.is_empty(), "may vouch for any site");
    for tree in permitted {
        match &tree.base {
            GeneralName::DNSName(d) => {
                ensure!(
                    d.trim_start_matches('.').eq_ignore_ascii_case("local"),
                    "may vouch for {d}"
                )
            }
            GeneralName::IPAddress(b) => ensure!(home_range(b), "may vouch for internet addresses"),
            other => bail!("may vouch for {other:?}"),
        }
    }
    let name = cert
        .subject()
        .iter_common_name()
        .next()
        .and_then(|n| n.as_str().ok())
        .context("no name")?
        .to_string();
    ensure!(name.starts_with("ZOOMRIYA Box"), "not a box's authority");
    let pem = format!(
        "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
        data_encoding::BASE64
            .encode(&der)
            .as_bytes()
            .chunks(64)
            .map(|c| std::str::from_utf8(c).unwrap_or_default())
            .collect::<Vec<_>>()
            .join("\n")
    );
    Ok(Authority {
        pem,
        name,
        serial: cert.raw_serial_as_string().replace(':', ""),
    })
}

/// An address range in a name constraint (address, then mask) inside the
/// home network's: 10/8, 172.16/12, 192.168/16, fc00::/7.
fn home_range(b: &[u8]) -> bool {
    let (addr, mask) = match b.len() {
        8 => {
            let a: [u8; 4] = b[..4].try_into().unwrap_or_default();
            let m: [u8; 4] = b[4..].try_into().unwrap_or_default();
            (IpAddr::from(a), u32::from_be_bytes(m).leading_ones())
        }
        32 => {
            let a: [u8; 16] = b[..16].try_into().unwrap_or_default();
            let m: [u8; 16] = b[16..].try_into().unwrap_or_default();
            (IpAddr::from(a), u128::from_be_bytes(m).leading_ones())
        }
        _ => return false,
    };
    match addr {
        IpAddr::V4(a) => {
            let o = a.octets();
            (o[0] == 10 && mask >= 8)
                || (o[0] == 172 && (o[1] & 0xf0) == 16 && mask >= 12)
                || (o[0] == 192 && o[1] == 168 && mask >= 16)
        }
        IpAddr::V6(a) => (a.octets()[0] & 0xfe) == 0xfc && mask >= 7,
    }
}

/// Trusts the box's authority on this laptop, unless it already does or the
/// person was already asked about this one. Asks the box for it.
pub async fn trust_box(store: &Store, upstream: &impl Upstream) -> Result<()> {
    let authority = fetch(upstream).await?;
    if store.read_text(ASKED)?.as_deref() == Some(authority.pem.as_str()) {
        return Ok(());
    }
    // A different one (the box was set up again): the old one goes first.
    remove(store);
    store.write_text(ASKED, &authority.pem)?;
    let offer = store.file(OFFER);
    store.write_text(OFFER, &authority.pem)?;
    // The system may ask the person: off the async threads while it waits.
    let added = {
        let (a, f) = (authority.clone(), offer.clone());
        tokio::task::spawn_blocking(move || add(&a, &f)).await?
    };
    if let Err(e) = added {
        let _ = std::fs::remove_file(&offer);
        return Err(e);
    }
    std::fs::rename(&offer, store.file(TRUSTED))?;
    info!(authority = %authority.name, "trusted the box's authority");
    Ok(())
}

/// Stops trusting the box's authority, if the app added it. Never fails: what
/// it can't remove is logged.
pub fn remove(store: &Store) {
    let file = store.file(TRUSTED);
    let Ok(Some(pem)) = store.read_text(TRUSTED) else {
        return;
    };
    match check(pem.as_bytes()).and_then(|a| take_out(&a, &file)) {
        Ok(()) => info!("removed the box's authority"),
        Err(e) => warn!("removing the box's authority: {e:#}"),
    }
    let _ = std::fs::remove_file(&file);
}

/// The files in the app's folder ([`crate::store`]).
const TRUSTED: &str = "authority.pem";
const ASKED: &str = "authority.asked";
const OFFER: &str = "authority.offer.pem";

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
fn add(_: &Authority, file: &Path) -> Result<()> {
    run(Command::new("security")
        .args(["add-trusted-cert", "-r", "trustRoot", "-p", "ssl", "-k"])
        .arg(keychain()?)
        .arg(file))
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
fn add(_: &Authority, file: &Path) -> Result<()> {
    run(Command::new("certutil")
        .args(["-user", "-addstore", "-f", "Root"])
        .arg(file))
}

#[cfg(windows)]
fn take_out(a: &Authority, _: &Path) -> Result<()> {
    run(Command::new("certutil").args(["-user", "-delstore", "Root", &a.serial]))
}

/// Linux: the NSS databases in the home folder, Chrome's made if missing.
#[cfg(all(unix, not(target_os = "macos")))]
fn databases(create: bool) -> Vec<std::path::PathBuf> {
    let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from) else {
        return Vec::new();
    };
    let mut dbs = Vec::new();
    let chrome = home.join(".pki/nssdb");
    if !chrome.join("cert9.db").exists() && create && which("certutil") {
        let made = std::fs::create_dir_all(&chrome).is_ok()
            && run(Command::new("certutil")
                .args(["-N", "--empty-password", "-d"])
                .arg(format!("sql:{}", chrome.display())))
            .is_ok();
        if !made {
            warn!("could not make Chrome's certificate list");
        }
    }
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
fn add(a: &Authority, file: &Path) -> Result<()> {
    ensure!(
        which("certutil"),
        "certutil is missing (libnss3-tools or nss-tools)"
    );
    let dbs = databases(true);
    ensure!(!dbs.is_empty(), "no browser certificate lists");
    let mut added = 0;
    for db in dbs {
        match run(Command::new("certutil")
            .args(["-A", "-t", "C,,", "-n", &a.name, "-i"])
            .arg(file)
            .arg("-d")
            .arg(format!("sql:{}", db.display())))
        {
            Ok(()) => added += 1,
            Err(e) => warn!("{}: {e:#}", db.display()),
        }
    }
    ensure!(added > 0, "added to no browser");
    Ok(())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn take_out(a: &Authority, _: &Path) -> Result<()> {
    if !which("certutil") {
        return Ok(());
    }
    for db in databases(false) {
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

    /// A box's authority, as the agent makes it (zoomriya-os certificate.go):
    /// P-256, name-constrained to .local and the home ranges.
    fn authority(permitted_dns: &[&str], ips: &[(IpAddr, u8)]) -> Vec<u8> {
        use rcgen::{
            BasicConstraints, CertificateParams, CidrSubnet, DistinguishedName, DnType,
            GeneralSubtree, IsCa, KeyPair, NameConstraints,
        };
        let mut p = CertificateParams::default();
        let mut dn = DistinguishedName::new();
        dn.push(DnType::OrganizationName, "ZOOMRIYA Box");
        dn.push(DnType::CommonName, "ZOOMRIYA Box zoomriya-7k2q");
        p.distinguished_name = dn;
        p.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        let mut permitted: Vec<GeneralSubtree> = permitted_dns
            .iter()
            .map(|d| GeneralSubtree::DnsName((*d).into()))
            .collect();
        permitted.extend(
            ips.iter().map(|(ip, bits)| {
                GeneralSubtree::IpAddress(CidrSubnet::from_addr_prefix(*ip, *bits))
            }),
        );
        if !permitted.is_empty() {
            p.name_constraints = Some(NameConstraints {
                permitted_subtrees: permitted,
                excluded_subtrees: vec![],
            });
        }
        p.self_signed(&KeyPair::generate().expect("key"))
            .expect("cert")
            .der()
            .to_vec()
    }

    fn home() -> Vec<(IpAddr, u8)> {
        vec![
            ("10.0.0.0".parse().expect("ip"), 8),
            ("172.16.0.0".parse().expect("ip"), 12),
            ("192.168.0.0".parse().expect("ip"), 16),
            ("fc00::".parse().expect("ip"), 7),
        ]
    }

    #[test]
    fn a_box_authority_is_accepted() {
        let a = check(&authority(&["local"], &home())).expect("accepted");
        assert_eq!(a.name, "ZOOMRIYA Box zoomriya-7k2q");
        assert!(a.pem.starts_with("-----BEGIN CERTIFICATE-----\n"));
        assert!(!a.serial.contains(':'));
        // The same from its PEM.
        assert_eq!(check(a.pem.as_bytes()).expect("pem"), a);
    }

    #[test]
    fn an_authority_without_limits_is_refused() {
        assert!(check(&authority(&[], &[])).is_err());
    }

    #[test]
    fn an_authority_for_internet_names_is_refused() {
        assert!(check(&authority(&["local", "com"], &home())).is_err());
        assert!(
            check(&authority(
                &["local"],
                &[("8.8.8.0".parse().expect("ip"), 24)]
            ))
            .is_err()
        );
        assert!(
            check(&authority(
                &["local"],
                &[("0.0.0.0".parse().expect("ip"), 0)]
            ))
            .is_err()
        );
    }

    #[test]
    fn home_ranges() {
        assert!(home_range(&[10, 0, 0, 0, 255, 0, 0, 0]));
        assert!(home_range(&[192, 168, 2, 0, 255, 255, 255, 0]));
        assert!(!home_range(&[192, 0, 0, 0, 255, 0, 0, 0]));
        assert!(!home_range(&[172, 32, 0, 0, 255, 240, 0, 0]));
    }
}
