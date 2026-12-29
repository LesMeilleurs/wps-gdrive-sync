use crate::types::NetworkStatus;
use chrono::Utc;
use serde::Deserialize;
use std::path::PathBuf;
#[cfg(any(target_os = "macos", target_os = "windows"))]
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

#[allow(dead_code)]
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HelperOutput {
    online: bool,
    low_data_mode: bool,
    expensive: bool,
}

pub trait NetworkProbe: Send + Sync {
    fn probe(&self) -> NetworkStatus;
}

pub struct SystemNetworkProbe {
    #[allow(dead_code)]
    resource_dir: Option<PathBuf>,
    cache_ttl: Duration,
    cache: Mutex<Option<(NetworkStatus, Instant)>>,
}

impl SystemNetworkProbe {
    pub fn new(resource_dir: Option<PathBuf>) -> Self {
        Self {
            resource_dir,
            cache_ttl: Duration::from_secs(15),
            cache: Mutex::new(None),
        }
    }

    pub fn get_status(&self, force_refresh: bool) -> NetworkStatus {
        if !force_refresh {
            if let Some((status, expires)) = self.cache.lock().unwrap().as_ref() {
                if Instant::now() < *expires {
                    return status.clone();
                }
            }
        }
        let fresh = self.probe();
        *self.cache.lock().unwrap() = Some((fresh.clone(), Instant::now() + self.cache_ttl));
        fresh
    }

    #[cfg(target_os = "macos")]
    fn probe_platform(&self) -> NetworkStatus {
        let checked_at = Utc::now().to_rfc3339();
        let mut candidates = Vec::new();
        if let Some(res) = &self.resource_dir {
            candidates.push(res.join("macos").join("check_low_data"));
            candidates.push(res.join("check_low_data"));
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                candidates.push(dir.join("../Resources/macos/check_low_data"));
                candidates.push(dir.join("check_low_data"));
            }
        }
        candidates.push(PathBuf::from("src-tauri/macos/check_low_data"));

        for bin in candidates {
            if bin.exists() {
                if let Ok(out) = Command::new(&bin).output() {
                    if out.status.success() {
                        if let Ok(txt) = String::from_utf8(out.stdout) {
                            if let Ok(parsed) = serde_json::from_str::<HelperOutput>(txt.trim()) {
                                return NetworkStatus {
                                    online: parsed.online,
                                    low_data_mode: parsed.low_data_mode || parsed.expensive,
                                    expensive: parsed.expensive,
                                    source: "macOS Network.framework".to_string(),
                                    checked_at,
                                };
                            }
                        }
                    }
                }
            }
        }

        NetworkStatus {
            online: true,
            low_data_mode: false,
            expensive: false,
            source: "macOS fallback".to_string(),
            checked_at,
        }
    }

    #[cfg(target_os = "windows")]
    fn probe_platform(&self) -> NetworkStatus {
        let checked_at = Utc::now().to_rfc3339();
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let ps_script = concat!(
            "$ErrorActionPreference='Stop'; ",
            "Add-Type -AssemblyName System.Runtime.WindowsRuntime | Out-Null; ",
            "$null = [Windows.Networking.Connectivity.NetworkInformation,Windows.Networking.Connectivity,ContentType=WindowsRuntime]; ",
            "$p = [Windows.Networking.Connectivity.NetworkInformation]::GetInternetConnectionProfile(); ",
            "if ($null -eq $p) { Write-Output '{\"online\":false,\"lowDataMode\":false,\"expensive\":false}' } ",
            "else { ",
            "$c = $p.GetConnectionCost(); ",
            "$t = $c.NetworkCostType.ToString(); ",
            "$m = ($t -eq 'Fixed') -or ($t -eq 'Variable') -or $c.OverDataLimit -or $c.ApproachingDataLimit -or $c.Roaming; ",
            "Write-Output ('{\"online\":true,\"lowDataMode\":' + $m.ToString().ToLower() + ',\"expensive\":' + $m.ToString().ToLower() + '}') ",
            "}"
        );

        let output = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", ps_script])
            .creation_flags(CREATE_NO_WINDOW)
            .output();

        if let Ok(out) = output {
            if out.status.success() {
                if let Ok(txt) = String::from_utf8(out.stdout) {
                    if let Ok(parsed) = serde_json::from_str::<HelperOutput>(txt.trim()) {
                        return NetworkStatus {
                            online: parsed.online,
                            low_data_mode: parsed.low_data_mode,
                            expensive: parsed.expensive,
                            source: "Windows WinRT ConnectionCost".to_string(),
                            checked_at,
                        };
                    }
                }
            }
        }

        NetworkStatus {
            online: true,
            low_data_mode: false,
            expensive: false,
            source: "Windows fallback".to_string(),
            checked_at,
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    fn probe_platform(&self) -> NetworkStatus {
        NetworkStatus {
            online: true,
            low_data_mode: false,
            expensive: false,
            source: "linux-default".to_string(),
            checked_at: Utc::now().to_rfc3339(),
        }
    }
}

impl NetworkProbe for SystemNetworkProbe {
    fn probe(&self) -> NetworkStatus {
        self.probe_platform()
    }
}
