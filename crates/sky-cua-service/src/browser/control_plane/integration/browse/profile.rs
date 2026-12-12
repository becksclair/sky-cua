//! Browse's public id is a reusable slug. Bind it to the paired extension's
//! non-secret UUID from the CLI, without opening any browser or relay files.
use super::*;
use sky_cua_platform::config::machine_config_path;
use std::{
    fs::{self, OpenOptions},
    io::{ErrorKind, Write},
    os::unix::fs::OpenOptionsExt,
    path::Path,
    process::Stdio,
    sync::OnceLock,
};
use tokio::process::Command;

const ALIAS: &str = "Another Browse profile name matches the selected id. Give that profile a distinct Browse name before retrying";
const SETUP: &str = "Run sky-cua-service setup-browse for Brave Default or configure both browse_id and browse_name, then restart Sky";
const CHANGED: &str = "Browse profile identity changed. Restore the original pairing or verify the intended profile and reset its Sky binding before setup";

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Pin {
    pub id: String,
    pub fingerprint: String,
}

pub(super) struct Selection {
    pub binary: String,
    pub id: String,
    explicit_name: Option<String>,
    path: PathBuf,
    expected: OnceLock<Pin>,
}

pub(super) fn binary(config: &BrowserControlConfig) -> Result<&str> {
    let binary = config.browse_binary.as_deref().unwrap_or("browse");
    ensure!(
        binary == "browse" || Path::new(binary).is_absolute(),
        "browse_binary must be an absolute path"
    );
    Ok(binary)
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub(super) fn binding_path(explicit: Option<&str>) -> Result<PathBuf> {
    let mut name = machine_config_path()
        .context("Set SKY_CUA_CONFIG_PATH for Browse")?
        .into_os_string();
    name.push(".browse-");
    if let Some(id) = explicit {
        name.push("override-");
        name.push(id);
    } else {
        name.push("Brave-Default");
    }
    name.push(".json");
    Ok(name.into())
}

fn read_pin(path: &Path) -> Result<Option<Pin>> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => bail!("Cannot read Browse profile binding. Check Sky config permissions"),
    };
    let pin: Pin = serde_json::from_slice(&bytes).context(CHANGED)?;
    ensure!(
        valid_id(&pin.id) && pin.fingerprint.len() == 64,
        "{CHANGED}"
    );
    Ok(Some(pin))
}

impl Pin {
    // Publish a complete file without replacing a concurrent setup's choice.
    pub(super) fn save(&self, path: &Path) -> Result<()> {
        let temp = path.with_extension(Uuid::new_v4().simple().to_string());
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&temp)
            .context("Cannot save Browse binding. Check Sky config directory permissions")?;
        let result = (|| {
            file.write_all(&serde_json::to_vec(self)?)?;
            file.sync_all()?;
            match fs::hard_link(&temp, path) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                    ensure!(read_pin(path)?.as_ref() == Some(self), "{CHANGED}");
                    Ok(())
                }
                Err(e) => Err(e).context("Cannot publish Browse profile binding"),
            }
        })();
        let _ = fs::remove_file(temp);
        result
    }
}

impl Selection {
    // The first mutation may persist a binding. Only compare the selected
    // target here. verify() checks the pairing fingerprint on every connection.
    pub(super) fn same_profile(&self, other: &Self) -> bool {
        self.binary == other.binary
            && self.id == other.id
            && self.explicit_name == other.explicit_name
            && self.path == other.path
    }

    pub fn load() -> Result<Self> {
        let config = load_machine_config()
            .map_err(|_| anyhow::anyhow!("Invalid Browse machine configuration"))?
            .browser_control;
        let binary = binary(&config)?.to_owned();
        let (id, path, expected) = match (&config.browse_id, &config.browse_name) {
            (Some(id), Some(name)) if valid_id(id) && !name.trim().is_empty() => {
                let path = binding_path(Some(id))?;
                let expected = read_pin(&path)?;
                (id.clone(), path, expected)
            }
            (None, None) => {
                let path = binding_path(None)?;
                let pin = read_pin(&path)?.context(SETUP)?;
                (pin.id.clone(), path, Some(pin))
            }
            _ => bail!(
                "Incomplete or invalid Browse profile override. Supply both browse_id and browse_name or remove both"
            ),
        };
        Ok(Self {
            binary,
            id,
            explicit_name: config.browse_name,
            path,
            expected: expected.map(OnceLock::from).unwrap_or_default(),
        })
    }

    pub async fn verify<'a>(&self, status: &'a Value, persist: bool) -> Result<(&'a Value, Pin)> {
        let (profile, pin) = identify(
            &self.binary,
            status,
            &self.id,
            self.explicit_name.as_deref(),
        )
        .await?;
        ensure!(
            self.expected.get_or_init(|| pin.clone()) == &pin,
            "{CHANGED}"
        );
        match read_pin(&self.path)? {
            Some(saved) => ensure!(saved == pin, "{CHANGED}"),
            None if self.explicit_name.is_none() => bail!("{SETUP}"),
            // Discovery is read-only. Pin an explicit override before its
            // first mutation without changing the Default binding.
            None if persist => pin.save(&self.path)?,
            None => {}
        }
        Ok((profile, pin))
    }
}

pub(super) async fn identify<'a>(
    binary: &str,
    status: &'a Value,
    id: &str,
    explicit_name: Option<&str>,
) -> Result<(&'a Value, Pin)> {
    let ext = &status["extension"];
    ensure!(
        ext["connected"] == true,
        "Browse extension disconnected. Open and pair the selected Chromium profile"
    );
    let browsers = ext["browsers"]
        .as_array()
        .context("Check Browse status for profile identities")?;
    let mut matches = browsers.iter().filter(|b| b["id"] == id);
    let profile = matches
        .next()
        .context("Selected Browse profile is disconnected. Open it and verify Browse pairing")?;
    ensure!(
        valid_id(id) && matches.next().is_none(),
        "Ambiguous Browse profile id. Check paired browsers and restart Browse"
    );
    // 0.4 tries names if a link drops between status and tabs.new.
    // Exclude aliases in live drivers and in offline pairings that can reconnect.
    ensure!(
        !browsers.iter().any(|b| b["id"] != id
            && b["name"]
                .as_str()
                .is_some_and(|name| name.to_lowercase() == id)),
        "{ALIAS}"
    );
    let name = field(profile, "name")?;
    ensure!(
        explicit_name.is_none_or(|expected| expected == name)
            && profile["connected"] == true
            && profile["driver"] == "cdp-extension"
            && profile["transport"] == "extension"
            && profile["unresponsive"] != true,
        "Wrong or unavailable Browse Chromium profile. Check the id and name"
    );
    // 0.4 rejects incompatible handshakes. The aggregate flag describes
    // only the default link. Never use another link's version for this one.
    ensure!(
        profile["protocolCompatible"] != false
            && (ext["protocolCompatible"] == true || profile["default"] == false)
            && field(profile, "version")?.starts_with("0.4.")
            && field(&status["relay"], "version")?.starts_with("0.4."),
        "Incompatible Browse relay or extension. Use Browse 0.4.x"
    );
    let output = Command::new(binary)
        .args(["pair", "--list"])
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .await
        .context("Cannot list Browse pairings. Check browse_binary")?;
    ensure!(
        output.status.success(),
        "Cannot verify profile. Check browse pair --list"
    );
    Ok((profile, paired(&output.stdout, id, name)?))
}

// v0.4 prints one unindented heading followed by profile, paired and
// last-seen lines. Refuse ambiguous or malformed records without echoing any.
fn paired(output: &[u8], id: &str, name: &str) -> Result<Pin> {
    const INVALID: &str = "Missing or ambiguous Browse pairing. Check browse pair --list and restore the selected profile";
    let mut lines = std::str::from_utf8(output).context(INVALID)?.lines();
    let mut found = None;
    while let Some(header) = lines.find(|line| !line.is_empty()) {
        if header.starts_with("The shared pairing code of an earlier version") {
            ensure!(lines.all(str::is_empty), "{INVALID}");
            break;
        }
        // Until its first connection a pairing has no id or name to check
        // against the relay's display-name fallback.
        ensure!(
            header != "(not connected yet)",
            "Unidentified Browse pairing. Connect each newly paired profile once, then retry"
        );
        let key = lines
            .next()
            .and_then(|s| s.strip_prefix("  profile    "))
            .context(INVALID)?;
        ensure!(
            lines.next().is_some_and(|s| s.starts_with("  paired     "))
                && lines.next().is_some_and(|s| s.starts_with("  last seen  ")),
            "{INVALID}"
        );
        let (slug, label) = header.split_once("  ").context(INVALID)?;
        ensure!(valid_id(slug), "{INVALID}");
        ensure!(slug == id || label.to_lowercase() != id, "{ALIAS}");
        if slug == id {
            ensure!(
                found.is_none() && name == label && Uuid::try_parse(key).is_ok(),
                "{INVALID}"
            );
            found = Some(Pin {
                id: id.into(),
                fingerprint: format!("{:x}", Sha256::digest(format!("{id}\0{name}\0{key}"))),
            });
        }
    }
    found.context(INVALID)
}
