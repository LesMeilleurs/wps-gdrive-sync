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
    let mut wps_cache = Vec::new();
    let mut gdrive = Vec::new();

    #[cfg(target_os = "macos")]
    {
        // Regular WPS sync / local document folders
        wps.push(home.join("WPS云文档"));
        wps.push(home.join("WPS Cloud"));
        wps.push(home.join("Documents/WPS云文档"));
        wps.push(home.join("Documents/WPS"));
        wps.push(home.join("Desktop/WPS云文档"));

        // WPS Cloud Docs internal cache folders
        wps_cache.push(home.join(
            "Library/Containers/com.kingsoft.wpsoffice.mac/Data/Library/Application Support/Kingsoft/WPS Cloud Files",
        ));
        wps_cache.push(home.join(
            "Library/Containers/com.kingsoft.wpsoffice.mac/Data/.kingsoft/office6/cloudfiles",
        ));
        wps_cache.push(home.join(
            "Library/Containers/com.kingsoft.wpsoffice.mac.global/Data/Library/Application Support/Kingsoft/WPS Cloud Files",
        ));
        wps_cache.push(home.join("Library/Application Support/Kingsoft/WPS Cloud Files"));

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
        let local_appdata = env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Local"));

        wps.push(home.join("WPS云文档"));
        wps.push(home.join("WPS Cloud"));
        wps.push(home.join("Documents").join("WPS云文档"));
        wps.push(home.join("Desktop").join("WPS云文档"));

        wps_cache.push(appdata.join("kingsoft").join("office6").join("cloudfiles"));
        wps_cache.push(local_appdata.join("Kingsoft").join("WPS Cloud Files"));
        wps_cache.push(appdata.join("Kingsoft").join("WPS Cloud Files"));
        wps_cache.push(home.join("WPS Cloud Files"));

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
        wps_cache.push(home.join(".local/share/Kingsoft/WPS Cloud Files"));
        gdrive.push(home.join("Google Drive"));
    }

    DetectedPaths {
        wps_candidates: filter_existing_dirs(wps),
        wps_cache_candidates: filter_existing_dirs(wps_cache),
        gdrive_candidates: filter_existing_dirs(gdrive),
    }
}
