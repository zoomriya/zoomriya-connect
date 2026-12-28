//! The person's own confirmation before unpairing: the system
//! asks, in its own window, so the app never sees a password.
//!
//! | System | What asks |
//! |---|---|
//! | Linux package | polkit, for the person's password (`linux/com.zoomriya.laptop.policy`) |
//! | Linux AppImage | polkit, for an administrator's password |
//! | macOS | Touch ID, or the person's password |
//! | Windows | Windows Hello or the PIN; without either, an administrator's approval |

use anyhow::Result;

/// Asks, and waits for the answer. `false`: the person cancelled.
#[cfg(target_os = "linux")]
pub fn confirm(_why: &str) -> Result<bool> {
    use std::process::Command;
    let status = if std::env::var_os("APPIMAGE").is_some() {
        Command::new("pkexec").arg("/usr/bin/true").status()?
    } else {
        let me = std::process::id().to_string();
        Command::new("pkcheck")
            .args(["--action-id", "com.zoomriya.laptop.unpair"])
            .args(["--process", &me, "--allow-user-interaction"])
            .status()?
    };
    Ok(status.success())
}

/// Asks, and waits for the answer. `false`: the person cancelled.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub fn confirm(why: &str) -> Result<bool> {
    use block2::RcBlock;
    use objc2::runtime::Bool;
    use objc2_foundation::{NSError, NSString};
    use objc2_local_authentication::{LAContext, LAPolicy};
    /// macOS's answer when this Mac has no password to ask for.
    const NO_PASSWORD: isize = -5;
    let (tx, rx) = std::sync::mpsc::channel();
    let answer = RcBlock::new(move |ok: Bool, error: *mut NSError| {
        // SAFETY: macOS passes a valid error, or null, for this call.
        let code = unsafe { error.as_ref() }.map(NSError::code);
        let _ = tx.send(ok.as_bool() || code == Some(NO_PASSWORD));
    });
    // "ZOOMRIYA Connect is trying to unpair from this box."
    let why = NSString::from_str(&why.to_lowercase());
    // SAFETY: the reason is not empty, as macOS requires, and the context and
    // the block live until the answer has come.
    let context = unsafe {
        let context = LAContext::new();
        context.evaluatePolicy_localizedReason_reply(
            LAPolicy::DeviceOwnerAuthentication,
            &why,
            &answer,
        );
        context
    };
    let sure = rx.recv()?;
    drop(context);
    Ok(sure)
}

/// Asks, and waits for the answer. `false`: the person cancelled.
#[cfg(windows)]
pub fn confirm(why: &str) -> Result<bool> {
    use std::os::windows::process::CommandExt as _;
    use windows::{
        Security::Credentials::UI::{UserConsentVerificationResult as Answer, UserConsentVerifier},
        core::HSTRING,
    };
    const NO_WINDOW: u32 = 0x0800_0000;
    let answer = UserConsentVerifier::RequestVerificationAsync(&HSTRING::from(why))
        .and_then(|asked| asked.join());
    match answer {
        Ok(Answer::Verified) => Ok(true),
        Ok(Answer::Canceled | Answer::RetriesExhausted) => Ok(false),
        // No PIN or Hello on this laptop.
        _ => Ok(std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command"])
            .arg("Start-Process cmd -ArgumentList '/c exit' -Verb RunAs -WindowStyle Hidden -ErrorAction Stop")
            .creation_flags(NO_WINDOW)
            .status()?
            .success()),
    }
}
