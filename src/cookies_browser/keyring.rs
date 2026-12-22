//! Where Chromium keeps the password its cookie key is made from: the Secret Service (GNOME Keyring, KeePassXC,
//! KDE's ksecretd) or KWallet on Linux, the Keychain on macOS, and DPAPI on Windows. Follows yt-dlp's
//! `_get_linux_keyring_password`, `_get_mac_keyring_password` and `_decrypt_windows_dpapi`.

/// A Linux password store, as Chromium's `SelectedLinuxBackend` names them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Keyring {
    Kwallet,
    Kwallet5,
    Kwallet6,
    GnomeKeyring,
    BasicText,
}

impl Keyring {
    pub const NAMES: &'static [&'static str] = &["BASICTEXT", "GNOMEKEYRING", "KWALLET", "KWALLET5", "KWALLET6"];

    pub fn parse(s: &str) -> Option<Keyring> {
        Some(match s.trim().to_ascii_uppercase().as_str() {
            "KWALLET" => Keyring::Kwallet,
            "KWALLET5" => Keyring::Kwallet5,
            "KWALLET6" => Keyring::Kwallet6,
            "GNOMEKEYRING" => Keyring::GnomeKeyring,
            "BASICTEXT" => Keyring::BasicText,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Keyring::Kwallet => "KWALLET",
            Keyring::Kwallet5 => "KWALLET5",
            Keyring::Kwallet6 => "KWALLET6",
            Keyring::GnomeKeyring => "GNOMEKEYRING",
            Keyring::BasicText => "BASICTEXT",
        }
    }
}

/// Chromium's `DesktopEnvironment` (base/nix/xdg_util.h).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Desktop {
    Other,
    Cinnamon,
    Deepin,
    Gnome,
    Kde3,
    Kde4,
    Kde5,
    Kde6,
    Pantheon,
    Ukui,
    Unity,
    Xfce,
    Lxqt,
}

/// Chromium's `GetDesktopEnvironment`, from the environment `env` gives.
pub fn desktop_environment(env: &dyn Fn(&str) -> Option<String>) -> Desktop {
    let session = env("DESKTOP_SESSION").unwrap_or_default();
    if let Some(xdg) = env("XDG_CURRENT_DESKTOP") {
        for part in xdg.split(':').map(str::trim) {
            match part {
                "Unity" => return if session.contains("gnome-fallback") { Desktop::Gnome } else { Desktop::Unity },
                "Deepin" => return Desktop::Deepin,
                "GNOME" => return Desktop::Gnome,
                "X-Cinnamon" => return Desktop::Cinnamon,
                "KDE" => {
                    return match env("KDE_SESSION_VERSION").as_deref() {
                        Some("5") => Desktop::Kde5,
                        Some("6") => Desktop::Kde6,
                        _ => Desktop::Kde4,
                    }
                }
                "Pantheon" => return Desktop::Pantheon,
                "XFCE" => return Desktop::Xfce,
                "UKUI" => return Desktop::Ukui,
                "LXQt" => return Desktop::Lxqt,
                _ => {}
            }
        }
    }
    match session.as_str() {
        "deepin" => return Desktop::Deepin,
        "mate" | "gnome" => return Desktop::Gnome,
        "kde4" | "kde-plasma" => return Desktop::Kde4,
        "kde" => return if env("KDE_SESSION_VERSION").is_some() { Desktop::Kde4 } else { Desktop::Kde3 },
        "xubuntu" => return Desktop::Xfce,
        "ukui" => return Desktop::Ukui,
        s if s.contains("xfce") => return Desktop::Xfce,
        _ => {}
    }
    if env("GNOME_DESKTOP_SESSION_ID").is_some() {
        return Desktop::Gnome;
    }
    if env("KDE_FULL_SESSION").is_some() {
        return if env("KDE_SESSION_VERSION").is_some() { Desktop::Kde4 } else { Desktop::Kde3 };
    }
    Desktop::Other
}

/// Chromium's `SelectBackend`: the store a browser on this desktop uses when not told otherwise.
pub fn choose_linux_keyring(desktop: Desktop) -> Keyring {
    match desktop {
        Desktop::Kde4 => Keyring::Kwallet,
        Desktop::Kde5 => Keyring::Kwallet5,
        Desktop::Kde6 => Keyring::Kwallet6,
        Desktop::Kde3 | Desktop::Lxqt | Desktop::Other => Keyring::BasicText,
        _ => Keyring::GnomeKeyring,
    }
}

/// The password from `keyring` for `browser_keyring_name` (`Chrome`, `Chromium`, `Brave`, ...). Ok(None) for
/// BASICTEXT, which needs none (all cookies are v10 then). As in yt-dlp, a store that answers nothing gives an empty
/// password (Chromium falls back to it too); the Err cases say why the store could not be read at all.
pub fn linux_password(browser_keyring_name: &str, keyring: Keyring) -> Result<Option<Vec<u8>>, String> {
    match keyring {
        Keyring::Kwallet | Keyring::Kwallet5 | Keyring::Kwallet6 => kwallet_password(browser_keyring_name, keyring).map(Some),
        Keyring::GnomeKeyring => secret_service_password(&format!("{browser_keyring_name} Safe Storage")).map(Some),
        Keyring::BasicText => Ok(None),
    }
}

fn which(cmd: &str) -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(cmd).is_file()))
        .unwrap_or(false)
}

/// KWallet's network wallet name (`KWallet::Wallet::NetworkWallet`), asked over D-Bus with `dbus-send`.
fn kwallet_network_wallet(keyring: Keyring) -> String {
    let (service, path) = match keyring {
        Keyring::Kwallet => ("org.kde.kwalletd", "/modules/kwalletd"),
        Keyring::Kwallet5 => ("org.kde.kwalletd5", "/modules/kwalletd5"),
        _ => ("org.kde.kwalletd6", "/modules/kwalletd6"),
    };
    let out = std::process::Command::new("dbus-send")
        .args(["--session", "--print-reply=literal", &format!("--dest={service}"), path, "org.kde.KWallet.networkWallet"])
        .stderr(std::process::Stdio::null())
        .output();
    match out {
        Ok(o) if o.status.success() => {
            let w = String::from_utf8_lossy(&o.stdout).trim().to_string();
            if w.is_empty() { "kdewallet".into() } else { w }
        }
        _ => "kdewallet".into(),
    }
}

fn kwallet_password(name: &str, keyring: Keyring) -> Result<Vec<u8>, String> {
    if !which("kwallet-query") {
        return Err(format!(
            "kwallet-query not found; it is needed to read the {} password from KWallet (it comes with the kwallet package)",
            name
        ));
    }
    let wallet = kwallet_network_wallet(keyring);
    let out = std::process::Command::new("kwallet-query")
        .args(["--read-password", &format!("{name} Safe Storage"), "--folder", &format!("{name} Keys"), &wallet])
        .stderr(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("could not run kwallet-query: {e}"))?;
    if !out.status.success() {
        return Err(format!("kwallet-query failed ({})", out.status));
    }
    if out.stdout.to_ascii_lowercase().starts_with(b"failed to read") {
        // KWallet has no entry: Chromium then used an empty password.
        return Ok(Vec::new());
    }
    let mut pw = out.stdout;
    while pw.last() == Some(&b'\n') {
        pw.pop();
    }
    Ok(pw)
}

/// The secret of the item labelled `label` in the Secret Service's default collection (as yt-dlp does: Chromium
/// lists every item and picks its own by label).
#[cfg(target_os = "linux")]
fn secret_service_password(label: &str) -> Result<Vec<u8>, String> {
    let label = label.to_string();
    // On its own thread: the caller may itself be inside a Tokio runtime.
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("could not start a runtime for D-Bus: {e}"))?;
        rt.block_on(async move {
            use secret_service::{EncryptionType, SecretService};
            let ss = SecretService::connect(EncryptionType::Dh)
                .await
                .map_err(|e| format!("could not connect to the Secret Service (GNOME keyring): {e}"))?;
            let col = ss.get_default_collection().await.map_err(|e| format!("Secret Service: no default keyring: {e}"))?;
            if col.is_locked().await.unwrap_or(false) {
                col.unlock().await.map_err(|e| format!("Secret Service: could not unlock the default keyring: {e}"))?;
            }
            let items = col.get_all_items().await.map_err(|e| format!("Secret Service: could not list items: {e}"))?;
            for item in items {
                if item.get_label().await.ok().as_deref() == Some(label.as_str()) {
                    return item.get_secret().await.map_err(|e| format!("Secret Service: could not read \"{label}\": {e}"));
                }
            }
            Err(format!("no \"{label}\" item in the Secret Service's default keyring"))
        })
    })
    .join()
    .map_err(|_| "the Secret Service lookup panicked".to_string())?
}

#[cfg(not(target_os = "linux"))]
fn secret_service_password(_label: &str) -> Result<Vec<u8>, String> {
    Err("the Secret Service is only read on Linux".into())
}

/// The browser's "Safe Storage" password from the macOS Keychain, through the `security` command as yt-dlp does.
#[allow(dead_code)]
pub fn mac_password(name: &str) -> Result<Vec<u8>, String> {
    let out = std::process::Command::new("security")
        .args(["find-generic-password", "-w", "-a", name, "-s", &format!("{name} Safe Storage")])
        .stderr(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("could not run `security`: {e}"))?;
    if !out.status.success() {
        return Err(format!("the Keychain has no \"{name} Safe Storage\" password (or access was refused)"));
    }
    let mut pw = out.stdout;
    while pw.last() == Some(&b'\n') {
        pw.pop();
    }
    Ok(pw)
}

/// Decrypts `data` with DPAPI (`CryptUnprotectData`) as the current Windows user.
#[cfg(windows)]
pub fn dpapi_decrypt(data: &[u8]) -> Option<Vec<u8>> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{CryptUnprotectData, CRYPT_INTEGER_BLOB};
    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
    let mut output = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
    // SAFETY: `input` points at `data`, which outlives the call; `output` is filled by the call and freed below.
    let ok = unsafe {
        CryptUnprotectData(&input, std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), std::ptr::null(), 0, &mut output)
    };
    if ok == 0 || output.pbData.is_null() {
        return None;
    }
    // SAFETY: on success `output.pbData` holds `output.cbData` bytes allocated with LocalAlloc.
    let out = unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec() };
    unsafe { LocalFree(output.pbData as _) };
    Some(out)
}

#[cfg(not(windows))]
#[allow(dead_code)]
pub fn dpapi_decrypt(_data: &[u8]) -> Option<Vec<u8>> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
    }

    #[test]
    fn picks_keyring_from_desktop() {
        let de = |p: &[(&str, &str)]| choose_linux_keyring(desktop_environment(&env(p)));
        assert_eq!(de(&[("XDG_CURRENT_DESKTOP", "KDE"), ("KDE_SESSION_VERSION", "6")]), Keyring::Kwallet6);
        assert_eq!(de(&[("XDG_CURRENT_DESKTOP", "KDE"), ("KDE_SESSION_VERSION", "5")]), Keyring::Kwallet5);
        assert_eq!(de(&[("XDG_CURRENT_DESKTOP", "ubuntu:GNOME")]), Keyring::GnomeKeyring);
        assert_eq!(de(&[("XDG_CURRENT_DESKTOP", "Unity"), ("DESKTOP_SESSION", "gnome-fallback")]), Keyring::GnomeKeyring);
        assert_eq!(de(&[("XDG_CURRENT_DESKTOP", "niri"), ("DESKTOP_SESSION", "niri")]), Keyring::BasicText);
        assert_eq!(de(&[("DESKTOP_SESSION", "xfce")]), Keyring::GnomeKeyring);
        assert_eq!(de(&[("KDE_FULL_SESSION", "true")]), Keyring::BasicText, "KDE3");
        assert_eq!(de(&[]), Keyring::BasicText);
    }
}
