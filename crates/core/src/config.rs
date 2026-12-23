use crate::error::{StudioError, StudioResult};
use crate::util::generate_token;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct AppPaths {
    pub data_dir: PathBuf,
    pub artifacts_dir: PathBuf,
    pub tmp_dir: PathBuf,
    pub projects_dir: PathBuf,
    pub assets_dir: PathBuf,
    pub downloads_dir: PathBuf,
    pub credentials_dir: PathBuf,
    pub logs_dir: PathBuf,
    pub backups_dir: PathBuf,
    pub archive_dir: PathBuf,
    pub samples_dir: PathBuf,
    pub db_path: PathBuf,
    pub token_path: PathBuf,
    pub daemon_info_path: PathBuf,
    pub python_worker: PathBuf,
    pub gsap_js: PathBuf,
    pub frontend_dir: PathBuf,
}

/// Locate the directory containing `python/`, `frontend/` and `assets/`.
/// Prefers the source tree the binary was built from, then an installed layout
/// (`<prefix>/bin/studio-daemon` with `<prefix>/share/youtube-studio/app/...`).
fn resolve_app_root() -> PathBuf {
    let source_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    if source_root.join("python/qwen_tts_worker.py").is_file() {
        return source_root;
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let installed = dir.join("../share/youtube-studio/app");
            if installed.join("python/qwen_tts_worker.py").is_file() {
                return installed;
            }
            let local = dir.join("app");
            if local.join("python/qwen_tts_worker.py").is_file() {
                return local;
            }
        }
    }
    source_root
}

fn set_private(path: &Path, mode: u32) -> StudioResult<()> {
    let mut perms = fs::metadata(path)?.permissions();
    perms.set_mode(mode);
    fs::set_permissions(path, perms)?;
    Ok(())
}

impl AppPaths {
    pub fn discover() -> StudioResult<Self> {
        let data_dir = match std::env::var("STUDIO_DATA_DIR") {
            Ok(v) if !v.trim().is_empty() => PathBuf::from(v),
            _ => {
                let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
                PathBuf::from(home).join(".local/share/youtube-studio")
            }
        };
        Self::for_data_dir(data_dir)
    }

    /// Build paths rooted at an explicit data directory (used by tests and tooling).
    pub fn for_data_dir(data_dir: PathBuf) -> StudioResult<Self> {
        let project_root = resolve_app_root();
        let python_worker = std::env::var("STUDIO_PYTHON_WORKER")
            .map(PathBuf::from)
            .unwrap_or_else(|_| project_root.join("python/qwen_tts_worker.py"));
        let gsap_js = std::env::var("STUDIO_GSAP_JS")
            .map(PathBuf::from)
            .unwrap_or_else(|_| project_root.join("assets/gsap.min.js"));
        let frontend_dir = std::env::var("STUDIO_FRONTEND_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| project_root.join("frontend"));
        let paths = Self {
            artifacts_dir: data_dir.join("artifacts"),
            tmp_dir: data_dir.join("tmp"),
            projects_dir: data_dir.join("projects"),
            assets_dir: data_dir.join("assets"),
            downloads_dir: data_dir.join("downloads"),
            credentials_dir: data_dir.join("credentials"),
            logs_dir: data_dir.join("logs"),
            backups_dir: data_dir.join("backups"),
            archive_dir: data_dir.join("archive"),
            samples_dir: data_dir.join("samples"),
            db_path: data_dir.join("studio.db"),
            token_path: data_dir.join("api-token"),
            daemon_info_path: data_dir.join("daemon.json"),
            python_worker,
            gsap_js,
            frontend_dir,
            data_dir,
        };
        paths.ensure()?;
        Ok(paths)
    }

    pub fn ensure(&self) -> StudioResult<()> {
        fs::create_dir_all(&self.data_dir)?;
        for dir in [
            &self.artifacts_dir,
            &self.tmp_dir,
            &self.projects_dir,
            &self.assets_dir,
            &self.downloads_dir,
            &self.credentials_dir,
            &self.logs_dir,
            &self.backups_dir,
            &self.archive_dir,
            &self.samples_dir,
        ] {
            fs::create_dir_all(dir)?;
        }
        // The data directory contains private working data and credentials.
        let _ = set_private(&self.data_dir, 0o700);
        let _ = set_private(&self.credentials_dir, 0o700);
        Ok(())
    }

    pub fn load_or_create_token(&self) -> StudioResult<String> {
        if self.token_path.exists() {
            let token = fs::read_to_string(&self.token_path)?.trim().to_string();
            if token.len() >= 32 {
                return Ok(token);
            }
        }
        let token = generate_token();
        fs::write(&self.token_path, format!("{token}\n"))?;
        set_private(&self.token_path, 0o600)?;
        Ok(token)
    }

    pub fn port(&self) -> u16 {
        std::env::var("STUDIO_PORT")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(47821)
    }

    pub fn job_dir(&self, job_id: &str) -> PathBuf {
        self.artifacts_dir.join(job_id)
    }

    pub fn job_tmp_dir(&self, job_id: &str) -> PathBuf {
        self.tmp_dir.join("jobs").join(job_id)
    }

    pub fn job_project_dir(&self, job_id: &str) -> PathBuf {
        self.projects_dir.join(job_id)
    }

    /// Mode-aware namespaces keep simulated test runs physically separate from real production
    /// artifacts, temp files and project folders.
    pub fn job_dir_for_mode(&self, job_id: &str, engine_mode: &str) -> PathBuf {
        if engine_mode == "simulated" {
            self.artifacts_dir.join("test-runs").join(job_id)
        } else {
            self.job_dir(job_id)
        }
    }

    pub fn job_tmp_dir_for_mode(&self, job_id: &str, engine_mode: &str) -> PathBuf {
        if engine_mode == "simulated" {
            self.tmp_dir.join("jobs").join("test-runs").join(job_id)
        } else {
            self.job_tmp_dir(job_id)
        }
    }

    pub fn job_project_dir_for_mode(&self, job_id: &str, engine_mode: &str) -> PathBuf {
        if engine_mode == "simulated" {
            self.projects_dir.join("test-runs").join(job_id)
        } else {
            self.job_project_dir(job_id)
        }
    }

    pub fn require_inside(&self, path: &Path) -> StudioResult<()> {
        let canon_root = self.data_dir.canonicalize().map_err(StudioError::from)?;
        let canon = path.canonicalize().map_err(StudioError::from)?;
        if !canon.starts_with(&canon_root) {
            return Err(StudioError::new(
                "path_outside_storage",
                "Refusing to access a path outside the studio data directory",
            ));
        }
        Ok(())
    }
}
