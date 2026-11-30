use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;
use tracing::info;

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct UserConfig {
    pub admin: i64,
    pub bot_token: String,
    #[serde(default)]
    pub member: Vec<i64>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct OpenListConfig {
    pub openlist_host: String,
    #[serde(default)]
    pub openlist_username: String,
    #[serde(default)]
    pub openlist_password: String,
    #[serde(default)]
    pub openlist_token: String,
    #[serde(default = "default_slash")]
    pub download_path: String,
    #[serde(default = "default_download_tool")]
    pub download_tool: String,
    #[serde(default)]
    pub library_account: Option<OpenListAccount>,
    #[serde(default)]
    pub media_types: Vec<MediaType>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct OpenListAccount {
    pub username: String,
    pub password: String,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct MediaType {
    pub id: String,
    pub label: String,
    pub inbox_path: String,
    pub videos_path: String,
    #[serde(default)]
    pub processor_profile: String,
}

fn default_slash() -> String {
    "/".to_string()
}

fn default_download_tool() -> String {
    "qbittorrent".to_string()
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct PanSouConfig {
    pub pansou_host: String,
    pub pansou_token: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ProxyConfig {
    #[serde(default)]
    pub enable: bool,
    pub hostname: String,
    pub port: u16,
    #[serde(default = "default_scheme")]
    pub scheme: String,
}

fn default_scheme() -> String {
    "http".to_string()
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct SearchConfig {
    #[serde(default = "default_sources")]
    pub allowed_sources: Vec<String>,
}

fn default_sources() -> Vec<String> {
    vec![
        "baidu".to_string(),
        "aliyun".to_string(),
        "quark".to_string(),
        "tianyi".to_string(),
        "115".to_string(),
        "pikpak".to_string(),
        "xunlei".to_string(),
        "123".to_string(),
        "magnet".to_string(),
        "ed2k".to_string(),
        "uc".to_string(),
        "sukebei".to_string(),
    ]
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self {
            allowed_sources: default_sources(),
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct SmartStrmConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub webhook_url: String,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct PostDownloadConfig {
    #[serde(default)]
    pub organize_by_code: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emby_merge_root: Option<String>,
    pub path_prefix: String,
    pub smartstrm_task_log: std::path::PathBuf,
    pub emby_url: String,
    pub emby_api_key_file: std::path::PathBuf,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Config {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_download: Option<PostDownloadConfig>,
    #[serde(default)]
    pub smartstrm: SmartStrmConfig,
    #[serde(default = "default_log_level")]
    pub log_level: String,
    #[serde(default)]
    pub user: UserConfig,
    #[serde(default)]
    pub web: Option<WebConfig>,
    pub openlist: OpenListConfig,
    pub pansou: Option<PanSouConfig>,
    pub proxy: Option<ProxyConfig>,
    #[serde(default)]
    pub search: SearchConfig,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct WebConfig {
    pub username: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub password_hash: String,
    #[serde(default)]
    pub secondary_password_hash: Option<String>,
    #[serde(default = "default_web_bind")]
    pub bind: String,
    #[serde(default = "default_cookie_secure")]
    pub cookie_secure: bool,
    /// Trust OIDC identity headers only when the TCP peer matches this proxy.
    #[serde(default)]
    pub trusted_proxy_ip: Option<std::net::IpAddr>,
    /// Optional root-owned or service-owned durable history of submitted task IDs.
    #[serde(default)]
    pub task_ids_file: Option<std::path::PathBuf>,
}

fn default_web_bind() -> String {
    "127.0.0.1:8080".into()
}
fn default_cookie_secure() -> bool {
    true
}

fn default_log_level() -> String {
    "INFO".to_string()
}

impl Config {
    pub fn load() -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let path = Path::new("config.yaml");
        let content = if path.exists() {
            info!("Loading config from config.yaml");
            fs::read_to_string(path)?
        } else {
            let example_path = Path::new("config.example.yaml");
            if example_path.exists() {
                info!("config.yaml not found, loading from config.example.yaml");
                fs::read_to_string(example_path)?
            } else {
                return Err("Neither config.yaml nor config.example.yaml exists".into());
            }
        };
        let config: Config = serde_yaml::from_str(&content)?;
        config.openlist.validate_media_types()?;
        config.smartstrm.validate()?;
        if let Some(post_download) = &config.post_download {
            post_download.validate()?;
        }
        Ok(config)
    }

    pub fn save(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.save_to(Path::new("config.yaml"))
    }

    fn save_to(&self, path: &Path) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let content = serde_yaml::to_string(self)?;
        fs::write(path, content)?;
        info!("Saved config to {}", path.display());
        Ok(())
    }

    /// Persist a candidate configuration before publishing it to readers.
    /// Failed writes leave the live in-memory configuration untouched.
    pub fn update_and_save<F>(
        &mut self,
        update: F,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>>
    where
        F: FnOnce(&mut Config),
    {
        self.update_and_save_to(Path::new("config.yaml"), update)
    }

    fn update_and_save_to<F>(
        &mut self,
        path: &Path,
        update: F,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>>
    where
        F: FnOnce(&mut Config),
    {
        let mut candidate = self.clone();
        update(&mut candidate);
        candidate.save_to(path)?;
        *self = candidate;
        Ok(())
    }
}

impl OpenListConfig {
    pub fn validate_media_types(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let mut ids = std::collections::HashSet::new();
        for media_type in &self.media_types {
            if media_type.id.is_empty()
                || media_type.id.len() > 64
                || !media_type
                    .id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                || !ids.insert(&media_type.id)
            {
                return Err("openlist.media_types contains an invalid or duplicate id".into());
            }
            for path in [&media_type.inbox_path, &media_type.videos_path] {
                let path = Path::new(path);
                if !path.is_absolute()
                    || path == Path::new("/")
                    || path.to_string_lossy().contains('\\')
                    || path.components().any(|part| {
                        matches!(
                            part,
                            std::path::Component::ParentDir | std::path::Component::CurDir
                        )
                    })
                {
                    return Err("openlist.media_types paths must be safe absolute paths below the storage root".into());
                }
            }
        }
        if !self.media_types.is_empty() && self.library_account.is_none() {
            return Err(
                "openlist.library_account is required when media_types are configured".into(),
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_config() -> Config {
        Config {
            post_download: None,
            smartstrm: SmartStrmConfig::default(),
            web: None,
            log_level: "INFO".into(),
            user: UserConfig {
                admin: 1,
                bot_token: "token".into(),
                member: vec![],
            },
            openlist: OpenListConfig {
                openlist_host: "http://localhost".into(),
                openlist_username: String::new(),
                openlist_password: String::new(),
                openlist_token: "secret".into(),
                download_path: "/old".into(),
                download_tool: "tool".into(),
                library_account: None,
                media_types: vec![],
            },
            pansou: None,
            proxy: None,
            search: SearchConfig::default(),
        }
    }

    #[test]
    fn old_configs_default_to_disabled_and_webhook_fields_round_trip() {
        let mut config = test_config();
        let mut old = serde_json::to_value(&config).unwrap();
        old.as_object_mut().unwrap().remove("smartstrm");
        let old: Config = serde_json::from_value(old).unwrap();
        assert!(!old.smartstrm.enabled);
        assert!(old.smartstrm.webhook_url.is_empty());
        config.smartstrm = SmartStrmConfig {
            enabled: true,
            webhook_url: "http://smartstrm:8024/webhook/example?task=115".into(),
        };
        let restored: Config =
            serde_yaml::from_str(&serde_yaml::to_string(&config).unwrap()).unwrap();
        assert!(restored.smartstrm.enabled);
        assert_eq!(restored.smartstrm.webhook_url, config.smartstrm.webhook_url);
    }

    #[test]
    fn failed_save_does_not_change_live_config() {
        let mut config = test_config();
        let invalid_path = Path::new("/definitely-missing-openlist-bot-dir/config.yaml");

        let result = config.update_and_save_to(invalid_path, |candidate| {
            candidate.openlist.download_path = "/new".into();
        });

        assert!(result.is_err());
        assert_eq!(config.openlist.download_path, "/old");
    }
}
