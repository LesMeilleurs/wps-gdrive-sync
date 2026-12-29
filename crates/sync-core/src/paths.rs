use crate::types::DetectedPaths;
use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::PathBuf;

fn home_dir() -> PathBuf {
    env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn filter_existing_dirs(candidates: Vec<PathBuf>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for p in candidates {
        if let Ok(canon) = fs::canonicalize(&p) {
            if canon.is_dir() {
                let s = canon.to_string_lossy().to_string();
                if seen.insert(s.clone()) {
                    out.push(s);
                }
            }
        }
    }
    out
}

pub fn detect_local_paths() -> DetectedPaths {
    let home = home_dir();
    let mut wps = Vec::new();
    let mut gdrive = Vec::new();

    #[cfg(target_os = "macos")]
    {
        wps.push(home.join("WPS云文档"));
        wps.push(home.join("WPS Cloud"));
        wps.push(home.join("Documents/WPS云文档"));
        wps.push(home.join("Documents/WPS"));
        wps.push(home.join("Library/Containers/com.kingsoft.wpsoffice.mac/Data/Library/Application Support/Kingsoft/WPS Cloud Files"));

        let cloud_storage = home.join("Library/CloudStorage");
        if let Ok(entries) = fs::read_dir(&cloud_storage) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_lowercase();
                if name.starts_with("googledrive") {
                    let root = entry.path();
                    gdrive.push(root.join("My Drive"));
                    gdrive.push(root.join("我的云端硬盘"));
                    gdrive.push(root);
                }
            }
        }
        gdrive.push(home.join("Google Drive/My Drive"));
        gdrive.push(home.join("Google Drive"));
    }

    #[cfg(target_os = "windows")]
    {
        let appdata = env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Roaming"));
        wps.push(home.join("WPS云文档"));
        wps.push(home.join("WPS Cloud"));
        wps.push(home.join("Documents").join("WPS云文档"));
        wps.push(home.join("Desktop").join("WPS云文档"));
        wps.push(appdata.join("kingsoft").join("office6").join("cloudfiles"));

        for letter in ["G", "H", "I", "J", "D", "E", "F"] {
            gdrive.push(PathBuf::from(format!("{letter}:\\我的云端硬盘")));
            gdrive.push(PathBuf::from(format!("{letter}:\\My Drive")));
        }
        gdrive.push(home.join("Google Drive"));
        gdrive.push(home.join("Google 云端硬盘"));
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        wps.push(home.join("WPS云文档"));
        wps.push(home.join("Documents/WPS"));
        gdrive.push(home.join("Google Drive"));
    }

    DetectedPaths {
        wps_candidates: filter_existing_dirs(wps),
        gdrive_candidates: filter_existing_dirs(gdrive),
    }
}
