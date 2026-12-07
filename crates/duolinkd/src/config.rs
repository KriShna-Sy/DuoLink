//! Command line options, this device's identity and its key material, and the
//! store of paired devices.

use duolink_proto::{Identity, UDP_PORT, kind, sanitize_name, spki_from_cert};
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, PrivateKeyDer};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::net::SocketAddr;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

pub struct Config {
    pub dir: PathBuf,
    pub device_id: String,
    pub device_name: String,
    pub device_type: String,
    pub cert: CertificateDer<'static>,
    pub key: PrivateKeyDer<'static>,
    pub spki: Vec<u8>,
    pub udp_port: u16,
    pub tcp_port: Option<u16>,
    pub announce_to: Vec<SocketAddr>,
    pub control_path: PathBuf,
    pub download_dir: PathBuf,
    /// Show notifications and touch the clipboard (off with --no-desktop).
    pub desktop: bool,
    /// Reach paired phones over Bluetooth when there is no LAN link (off with --no-bluetooth).
    pub bluetooth: bool,
    /// Accept raw packets on the control socket (tests only).
    pub allow_raw: bool,
}

pub const USAGE: &str =
    "usage: duolinkd [--config-dir DIR] [--name NAME] [--udp-port N] [--tcp-port N]
                [--announce ADDR:PORT]... [--control PATH] [--download-dir DIR]
                [--no-desktop] [--no-bluetooth]

Runs the Duolink service: finds phones on the local network, keeps an
encrypted link to paired ones, and takes commands from `duolink`.";

struct Args {
    dir: Option<PathBuf>,
    name: Option<String>,
    udp_port: u16,
    tcp_port: Option<u16>,
    announce: Vec<SocketAddr>,
    control: Option<PathBuf>,
    download: Option<PathBuf>,
    desktop: bool,
    bluetooth: bool,
    allow_raw: bool,
}

fn parse_args() -> Result<Args, String> {
    let mut a = Args {
        dir: None,
        name: None,
        udp_port: UDP_PORT,
        tcp_port: None,
        announce: vec![],
        control: None,
        download: None,
        desktop: true,
        bluetooth: true,
        allow_raw: false,
    };
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        let mut val = || it.next().ok_or_else(|| format!("{flag} needs a value"));
        match flag.as_str() {
            "--config-dir" => a.dir = Some(val()?.into()),
            "--name" => a.name = Some(val()?),
            "--udp-port" => a.udp_port = val()?.parse().map_err(|_| "bad --udp-port")?,
            "--tcp-port" => a.tcp_port = Some(val()?.parse().map_err(|_| "bad --tcp-port")?),
            "--announce" => a.announce.push(
                val()?
                    .parse()
                    .map_err(|_| "bad --announce, want ADDR:PORT")?,
            ),
            "--control" => a.control = Some(val()?.into()),
            "--download-dir" => a.download = Some(val()?.into()),
            "--no-desktop" => a.desktop = false,
            "--no-bluetooth" => a.bluetooth = false,
            "--allow-raw" => a.allow_raw = true,
            "-h" | "--help" => return Err(USAGE.into()),
            "-V" | "--version" => return Err(format!("duolinkd {}", env!("CARGO_PKG_VERSION"))),
            other => return Err(format!("unknown option {other}\n\n{USAGE}")),
        }
    }
    Ok(a)
}

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| "/tmp".into())
}

pub fn default_config_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".config"))
        .join("duolink")
}

/// Shared with the CLI: `$XDG_RUNTIME_DIR/duolink.sock`.
pub fn default_control_path() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("duolink.sock")
}

/// The user's Downloads folder, from `user-dirs.dirs` when set.
fn download_dir() -> PathBuf {
    let cfg = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".config"));
    if let Ok(text) = fs::read_to_string(cfg.join("user-dirs.dirs")) {
        for line in text.lines() {
            if let Some(v) = line.trim().strip_prefix("XDG_DOWNLOAD_DIR=") {
                let v = v.trim_matches('"');
                let path = match v.strip_prefix("$HOME") {
                    Some(rest) => home().join(rest.trim_start_matches('/')),
                    None => PathBuf::from(v),
                };
                if path.is_absolute() && path != home() {
                    return path;
                }
            }
        }
    }
    home().join("Downloads")
}

fn hostname() -> String {
    fs::read_to_string("/proc/sys/kernel/hostname")
        .map(|s| sanitize_name(&s))
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Linux computer".into())
}

fn device_type() -> &'static str {
    let has_battery = fs::read_dir("/sys/class/power_supply")
        .map(|d| {
            d.flatten()
                .any(|e| e.file_name().to_string_lossy().starts_with("BAT"))
        })
        .unwrap_or(false);
    if has_battery { "laptop" } else { "desktop" }
}

/// Writes a file readable only by the owner.
pub fn write_private(path: &Path, data: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let tmp = path.with_extension("tmp");
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)?;
    f.write_all(data)?;
    f.sync_all()?;
    fs::rename(tmp, path)
}

fn generate_identity(dir: &Path) -> io::Result<()> {
    let id = uuid::Uuid::new_v4().simple().to_string();
    let key = rcgen::KeyPair::generate().map_err(io::Error::other)?;
    let mut params = rcgen::CertificateParams::default();
    let mut dn = rcgen::DistinguishedName::new();
    dn.push(rcgen::DnType::CommonName, id.as_str());
    dn.push(rcgen::DnType::OrganizationName, "KDE");
    dn.push(rcgen::DnType::OrganizationalUnitName, "Kde connect");
    params.distinguished_name = dn;
    params.not_before = rcgen::date_time_ymd(2024, 1, 1);
    params.not_after = rcgen::date_time_ymd(2034, 1, 1);
    let cert = params.self_signed(&key).map_err(io::Error::other)?;
    write_private(&dir.join("private_key.pem"), key.serialize_pem().as_bytes())?;
    write_private(&dir.join("certificate.pem"), cert.pem().as_bytes())?;
    write_private(&dir.join("device_id"), id.as_bytes())?;
    Ok(())
}

impl Config {
    pub fn load() -> Result<Config, String> {
        let args = parse_args()?;
        let dir = args.dir.unwrap_or_else(default_config_dir);
        fs::create_dir_all(dir.join("trusted"))
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
        if !dir.join("device_id").exists() {
            generate_identity(&dir).map_err(|e| format!("cannot create device keys: {e}"))?;
        }
        let read =
            |name: &str| fs::read(dir.join(name)).map_err(|e| format!("cannot read {name}: {e}"));
        let device_id = String::from_utf8_lossy(&read("device_id")?)
            .trim()
            .to_owned();
        let cert = CertificateDer::from_pem_slice(&read("certificate.pem")?)
            .map_err(|e| format!("bad certificate: {e}"))?;
        let key = PrivateKeyDer::from_pem_slice(&read("private_key.pem")?)
            .map_err(|e| format!("bad private key: {e}"))?;
        let spki = spki_from_cert(&cert)
            .ok_or("certificate has no public key")?
            .to_vec();
        let announce_to = if args.announce.is_empty() {
            vec![SocketAddr::from(([255, 255, 255, 255], UDP_PORT))]
        } else {
            args.announce
        };
        Ok(Config {
            device_name: args
                .name
                .map(|n| sanitize_name(&n))
                .filter(|n| !n.is_empty())
                .unwrap_or_else(hostname),
            device_type: device_type().into(),
            device_id,
            cert,
            key,
            spki,
            udp_port: args.udp_port,
            tcp_port: args.tcp_port,
            announce_to,
            control_path: args.control.unwrap_or_else(default_control_path),
            download_dir: args.download.unwrap_or_else(download_dir),
            desktop: args.desktop,
            bluetooth: args.bluetooth,
            allow_raw: args.allow_raw,
            dir,
        })
    }

    pub fn identity(&self, tcp_port: Option<u16>) -> Identity {
        let caps = |v: &[&str]| v.iter().map(|s| s.to_string()).collect();
        Identity {
            device_id: self.device_id.clone(),
            device_name: self.device_name.clone(),
            device_type: self.device_type.clone(),
            protocol_version: duolink_proto::PROTOCOL_VERSION,
            incoming_capabilities: caps(&[
                kind::PING,
                kind::BATTERY,
                kind::NOTIFICATION,
                kind::CLIPBOARD,
                kind::CLIPBOARD_CONNECT,
                kind::SHARE_REQUEST,
                kind::TELEPHONY,
                kind::SMS_MESSAGES,
            ]),
            outgoing_capabilities: caps(&[
                kind::PING,
                kind::NOTIFICATION_REQUEST,
                kind::NOTIFICATION_REPLY,
                kind::CLIPBOARD,
                kind::SHARE_REQUEST,
                kind::TELEPHONY_MUTE,
                kind::SMS_REQUEST,
                kind::SMS_REQUEST_CONVERSATIONS,
                kind::SMS_REQUEST_CONVERSATION,
            ]),
            tcp_port,
            addresses: Vec::new(),
        }
    }
}

/// A paired device as stored in `trusted/<id>.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrustedDevice {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    /// Peer certificate in DER, hex encoded.
    pub cert: String,
    /// Where the device was last reached (ip:port of its TCP listener), newest
    /// first. Redialed when it is not on the local network, e.g. over Tailscale.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub addresses: Vec<String>,
}

pub fn hex(data: &[u8]) -> String {
    data.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

pub fn load_trusted(dir: &Path) -> Vec<(String, TrustedDevice)> {
    let Ok(entries) = fs::read_dir(dir.join("trusted")) else {
        return vec![];
    };
    entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let id = name.strip_suffix(".json")?.to_owned();
            if !duolink_proto::is_valid_device_id(&id) {
                return None;
            }
            let dev: TrustedDevice = serde_json::from_slice(&fs::read(e.path()).ok()?).ok()?;
            Some((id, dev))
        })
        .collect()
}

pub fn save_trusted(dir: &Path, id: &str, dev: &TrustedDevice) -> io::Result<()> {
    let data = serde_json::to_vec_pretty(dev).map_err(io::Error::other)?;
    write_private(&dir.join("trusted").join(format!("{id}.json")), &data)
}

pub fn remove_trusted(dir: &Path, id: &str) {
    let _ = fs::remove_file(dir.join("trusted").join(format!("{id}.json")));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trip() {
        let data = [0u8, 1, 0xab, 0xff];
        assert_eq!(unhex(&hex(&data)).unwrap(), data);
        assert!(unhex("abc").is_none());
        assert!(unhex("zz").is_none());
    }
}
