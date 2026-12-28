use std::{
    env, fs,
    io::Write,
    net::SocketAddr,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, ValueEnum};
use serde::Deserialize;

#[derive(Parser)]
#[command(version, about = "Read-only Bambu A1 monitor")]
pub struct Args {
    /// Read settings from this TOML file (default: config.toml for a real printer).
    #[arg(short, long)]
    pub config: Option<PathBuf>,
    /// Use a synthetic printer. Without a config, use data/mock.sqlite and data/mock-token.
    #[arg(long)]
    pub mock_printer: bool,
    /// Override the configured HTTP listen address.
    #[arg(long)]
    pub listen: Option<SocketAddr>,
    /// Repeat this scenario. A normal print takes about 100 ticks.
    #[arg(long, value_enum, default_value_t, requires = "mock_printer")]
    pub mock_scenario: Scenario,
    /// Play a JSON Lines file once and hold the final snapshot.
    #[arg(long, requires = "mock_printer", conflicts_with = "mock_scenario")]
    pub mock_replay: Option<PathBuf>,
    #[arg(long, default_value_t = 1000, requires = "mock_printer",
        value_parser = clap::value_parser!(u64).range(10..=60_000))]
    pub mock_interval_ms: u64,
}

#[derive(Clone, Copy, Default, ValueEnum)]
pub enum Scenario {
    #[default]
    Normal,
    Pause,
    Filament,
    Failure,
    Cancel,
    Disconnect,
    Malformed,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub server: Server,
    pub printer: Option<Printer>,
    pub camera: Camera,
    pub logging: Logging,
    pub notifications: Notifications,
}

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Server {
    pub listen: SocketAddr,
    pub database: PathBuf,
    pub api_token_env: String,
}

impl Default for Server {
    fn default() -> Self {
        Self {
            listen: ([127, 0, 0, 1], 8080).into(),
            database: "data/monitor.sqlite".into(),
            api_token_env: "BAMBU_API_TOKEN".into(),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Printer {
    pub name: String,
    pub host: String,
    pub serial: String,
    pub tls_sha256: String,
    #[serde(default = "access_env")]
    access_code_env: String,
    #[serde(default = "stale_seconds")]
    pub stale_seconds: u64,
}

fn access_env() -> String {
    "BAMBU_ACCESS_CODE".into()
}
fn stale_seconds() -> u64 {
    90
}

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Camera {
    pub enabled: bool,
    pub idle_disconnect_seconds: u64,
    pub tls_sha256: Option<String>,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            enabled: true,
            idle_disconnect_seconds: 15,
            tls_sha256: None,
        }
    }
}

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Logging {
    pub level: String,
}

impl Default for Logging {
    fn default() -> Self {
        Self {
            level: "info".into(),
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Notifications {
    pub enabled: bool,
    pub team_id: String,
    pub key_id: String,
    pub bundle_id: String,
    pub signing_key: PathBuf,
    pub environment: crate::notifications::Environment,
}

// Keep secrets out of Debug, user-facing errors and configuration files.
pub struct PrinterAccess {
    pub printer: Printer,
    pub code: String,
    pub mqtt_pin: [u8; 32],
    pub camera_pin: [u8; 32],
}

pub struct Settings {
    pub config: Config,
    pub api_token: String,
    pub access: Option<PrinterAccess>,
    pub scenario: Scenario,
    pub replay: Option<String>,
    pub tick: Duration,
}

impl Args {
    pub fn load(self) -> Result<Settings> {
        let quick_mock = self.mock_printer && self.config.is_none();
        let mut config = if quick_mock {
            let mut c = Config::default();
            c.server.database = "data/mock.sqlite".into();
            c
        } else {
            let path = self.config.unwrap_or_else(|| "config.toml".into());
            let contents = fs::read_to_string(&path)
                .with_context(|| format!("Cannot read {}", path.display()))?;
            toml::from_str::<Config>(&contents).map_err(|e| {
                // The TOML diagnostic can include the source line.
                anyhow::anyhow!(
                    "Invalid configuration at byte {}",
                    e.span().map_or(0, |s| s.start)
                )
            })?
        };
        if let Some(addr) = self.listen {
            config.server.listen = addr;
        }
        ensure!(
            config.camera.idle_disconnect_seconds <= 3600,
            "Camera idle time exceeds one hour"
        );
        let api_token = match secret(&config.server.api_token_env)? {
            Some(token) => token,
            None if quick_mock && config.server.listen.ip().is_loopback() => mock_token()?,
            None => bail!("Set the API token environment variable or its _FILE path"),
        };
        ensure!(
            (32..=512).contains(&api_token.len())
                && api_token.bytes().all(|b| b.is_ascii_graphic()),
            "Use an API token with 32 to 512 printable ASCII characters and no spaces"
        );

        let access = if self.mock_printer {
            None
        } else {
            let printer = config
                .printer
                .take()
                .context("Missing [printer] settings")?;
            ensure!(
                !printer.host.is_empty() && !printer.name.trim().is_empty(),
                "Set the printer host and name"
            );
            ensure!(
                (1..=64).contains(&printer.serial.len())
                    && printer.serial.bytes().all(|c| c.is_ascii_alphanumeric()),
                "Invalid printer serial number"
            );
            ensure!(
                (10..=3600).contains(&printer.stale_seconds),
                "Set stale_seconds between 10 and 3600"
            );
            let mqtt_pin = fingerprint(&printer.tls_sha256)?;
            let camera_pin = config
                .camera
                .tls_sha256
                .as_deref()
                .map(fingerprint)
                .transpose()?
                .unwrap_or(mqtt_pin);
            let code = secret(&printer.access_code_env)?.context("Missing printer access code")?;
            ensure!(
                (1..=32).contains(&code.len()) && code.bytes().all(|c| c.is_ascii_graphic()),
                "Invalid access code format"
            );
            Some(PrinterAccess {
                printer,
                code,
                mqtt_pin,
                camera_pin,
            })
        };
        let replay = if let Some(path) = self.mock_replay {
            use std::io::Read;
            let mut lines = String::new();
            let max = 8 * 1024 * 1024;
            fs::File::open(path)?
                .take(max + 1)
                .read_to_string(&mut lines)?;
            ensure!(
                !lines.trim().is_empty() && lines.len() <= max as usize,
                "Use a nonempty replay file of at most 8 MiB"
            );
            Some(lines)
        } else {
            None
        };
        Ok(Settings {
            replay,
            config,
            api_token,
            access,
            scenario: self.mock_scenario,
            tick: Duration::from_millis(self.mock_interval_ms),
        })
    }
}

fn fingerprint(input: &str) -> Result<[u8; 32]> {
    let mut pin = [0; 32];
    hex::decode_to_slice(input.replace(':', ""), &mut pin)
        .context("Expected a SHA-256 certificate fingerprint")?;
    Ok(pin)
}

pub fn read_private_file(path: &Path) -> Result<Vec<u8>> {
    let file = fs::File::open(path).context("Cannot open credential file")?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.mode() & 0o077 == 0 && metadata.len() <= 16_384,
        "Use a private credential file (mode 0600 or 0400, maximum 16 KiB)"
    );
    let mut buf = Vec::new();
    std::io::Read::read_to_end(&mut std::io::Read::take(file, 16_385), &mut buf)?;
    ensure!(buf.len() <= 16_384, "Credential file is too large");
    Ok(buf)
}

fn secret(key: &str) -> Result<Option<String>> {
    ensure!(
        !key.is_empty() && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
        "Invalid credential variable name"
    );
    if let Some(path) = env::var_os(format!("{key}_FILE")) {
        let contents = read_private_file(Path::new(&path))?;
        return Ok(Some(String::from_utf8(contents)?.trim_end().to_string()));
    }
    env::var_os(key)
        .map(|s| {
            s.into_string()
                .map_err(|_| anyhow::anyhow!("Invalid credential encoding"))
        })
        .transpose()
}

fn mock_token() -> Result<String> {
    fs::create_dir_all("data")?;
    let path = Path::new("data/mock-token");
    match fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)
    {
        Ok(mut file) => writeln!(file, "{}", hex::encode(rand::random::<[u8; 32]>()))?,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    eprintln!("Mock API token file: data/mock-token");
    Ok(String::from_utf8(read_private_file(path)?)?
        .trim_end()
        .to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_printer_is_the_default() {
        let args = Args::try_parse_from(["monitor"]).unwrap();
        assert!(!args.mock_printer);
        assert!(Args::try_parse_from(["monitor", "--mock-scenario", "failure"]).is_err());
        assert!(
            Args::try_parse_from(["monitor", "--mock-printer", "--mock-interval-ms", "0"]).is_err()
        );
    }

    #[test]
    fn pins_must_be_complete() {
        assert_eq!(fingerprint(&["aa"; 32].join(":")).unwrap(), [0xaa; 32]);
        assert!(fingerprint("012345").is_err());
    }
}
