use crate::config::Config;
use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION, CONTENT_TYPE};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, RwLock};
use tracing::warn;

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct OpenListAPIResponse<T> {
    pub code: i32,
    pub message: String,
    pub data: Option<T>,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct FileItem {
    pub name: String,
    pub size: i64,
    pub created: Option<String>,
    pub is_dir: bool,
    pub modified: Option<String>,
    #[serde(rename = "type")]
    pub item_type: i32,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct FileInfo {
    pub name: String,
    pub size: i64,
    pub is_dir: bool,
    pub modified: Option<String>,
    pub sign: Option<String>,
    pub thumb: Option<String>,
    #[serde(rename = "type")]
    pub item_type: i32,
    pub raw_url: Option<String>,
    pub readme: Option<String>,
    pub provider: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct StorageInfo {
    pub id: i64,
    pub mount_path: Option<String>,
    pub remark: Option<String>,
    #[serde(default)]
    pub disabled: bool,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct TaskInfo {
    pub id: String,
    pub name: String,
    pub status: Option<String>,
    pub state: Option<u8>,
    pub start_time: Option<String>,
    #[serde(default)]
    pub progress: f64,
    #[serde(default)]
    pub total_bytes: i64,
    pub error: Option<String>,
}

impl TaskInfo {
    pub fn succeeded(&self) -> bool {
        // OpenList's tache StateSucceeded value. Older responses may omit state.
        self.state.is_none_or(|state| state == 2) && self.error.as_deref().unwrap_or("").is_empty()
    }
}

#[derive(Clone)]
pub struct OpenListClient {
    client: reqwest::Client,
    host: String,
    token: Arc<RwLock<String>>,
    credentials: Option<(String, String)>,
    last_token_at: Arc<Mutex<Option<Instant>>>,
    refresh_lock: Arc<Mutex<()>>,
}

impl OpenListClient {
    pub fn new(config: &Config, client: reqwest::Client) -> Self {
        Self::with_account(
            config.openlist.openlist_host.clone(),
            config.openlist.openlist_token.clone(),
            (!config.openlist.openlist_username.is_empty()
                || !config.openlist.openlist_password.is_empty())
            .then(|| {
                (
                    config.openlist.openlist_username.clone(),
                    config.openlist.openlist_password.clone(),
                )
            }),
            client,
        )
    }

    pub fn with_account(
        host: String,
        token: String,
        credentials: Option<(String, String)>,
        client: reqwest::Client,
    ) -> Self {
        Self {
            client,
            host,
            token: Arc::new(RwLock::new(token)),
            credentials,
            last_token_at: Arc::new(Mutex::new(None)),
            refresh_lock: Arc::new(Mutex::new(())),
        }
    }

    fn headers(&self, token: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        match HeaderValue::from_str(token) {
            Ok(val) => {
                headers.insert(AUTHORIZATION, val);
            }
            Err(_) => {
                warn!("OpenList token contains invalid characters; Authorization header left empty")
            }
        }
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert("User-Agent", HeaderValue::from_static("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/112.0.0.0 Safari/537.36"));
        headers
    }

    async fn authorization_headers(
        &self,
    ) -> Result<HeaderMap, Box<dyn std::error::Error + Send + Sync>> {
        if self.credentials.is_some() {
            let due = self
                .last_token_at
                .lock()
                .await
                .is_none_or(|issued| issued.elapsed() >= Duration::from_secs(24 * 60 * 60));
            if due {
                let _guard = self.refresh_lock.lock().await;
                let due = self
                    .last_token_at
                    .lock()
                    .await
                    .is_none_or(|issued| issued.elapsed() >= Duration::from_secs(24 * 60 * 60));
                if due {
                    self.authenticate_user().await?;
                }
            }
        }
        let token = self.token.read().await.clone();
        Ok(self.headers(&token))
    }

    async fn authenticate_user(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let Some((username, password)) = &self.credentials else {
            return Err("OpenList service-account credentials are not configured".into());
        };
        if username.is_empty() || password.is_empty() {
            return Err("Configure both OpenList username and password".into());
        }
        let password_hash = format!(
            "{:x}",
            Sha256::digest(format!("{password}-https://github.com/alist-org/alist").as_bytes())
        );
        let response = self
            .client
            .post(format!(
                "{}/api/auth/login/hash",
                self.host.trim_end_matches('/')
            ))
            .json(&serde_json::json!({"username":username,"password":password_hash}))
            .send()
            .await?;
        if !response.status().is_success() {
            return Err("OpenList service-account authentication failed".into());
        }
        let response: OpenListAPIResponse<serde_json::Value> = response.json().await?;
        let token = response
            .data
            .and_then(|data| {
                data.get("token")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            })
            .filter(|token| !token.is_empty())
            .ok_or("OpenList service-account authentication returned no token")?;
        if response.code != 200 {
            return Err("OpenList service-account authentication was rejected".into());
        }
        *self.token.write().await = token;
        *self.last_token_at.lock().await = Some(Instant::now());
        Ok(())
    }

    pub async fn login(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        if self.credentials.is_none() && self.token.read().await.is_empty() {
            return Err("Configure an OpenList user account or token".into());
        }
        if self.credentials.is_some() {
            self.authenticate_user().await?;
        }
        self.fs_list("/").await.map(|_| ())
    }

    /// List a directory without forcing OpenList to re-index the backend.
    /// Use this for interactive browsing so每次点目录不会把 115/阿里云等云盘
    /// 全量刷新一遍（慢且易触发风控）。
    pub async fn fs_list(
        &self,
        path: &str,
    ) -> Result<Vec<FileItem>, Box<dyn std::error::Error + Send + Sync>> {
        self.fs_list_inner(path, false, false).await
    }

    /// List a directory and force OpenList to refresh its cache for that path.
    /// Only the explicit `/refresh` command should need this.
    pub async fn fs_list_refresh(
        &self,
        path: &str,
    ) -> Result<Vec<FileItem>, Box<dyn std::error::Error + Send + Sync>> {
        self.fs_list_inner(path, true, false).await
    }

    pub async fn fs_list_refresh_verified(
        &self,
        path: &str,
    ) -> Result<Vec<FileItem>, Box<dyn std::error::Error + Send + Sync>> {
        self.fs_list_inner(path, true, true).await
    }

    pub async fn fs_list_refresh_page(
        &self,
        path: &str,
        per_page: usize,
    ) -> Result<(Vec<FileItem>, bool), Box<dyn std::error::Error + Send + Sync>> {
        if per_page == 0 || per_page > 100 {
            return Err("OpenList page size must be between 1 and 100".into());
        }
        let url = format!("{}/api/fs/list", self.host.trim_end_matches('/'));
        let body = serde_json::json!({
            "path": path,
            "page": 1,
            "per_page": per_page,
            "refresh": true
        });
        let response = self
            .client
            .post(&url)
            .headers(self.authorization_headers().await?)
            .json(&body)
            .send()
            .await?;
        let status = response.status();
        let text = response.text().await?;
        if !status.is_success() {
            return Err(format!("fs_list failed: {}", status).into());
        }
        let response: OpenListAPIResponse<serde_json::Value> = serde_json::from_str(&text)?;
        if response.code != 200 {
            return Err(format!("fs_list API error: {}", response.message).into());
        }
        let data = response
            .data
            .ok_or("OpenList returned no directory listing")?;
        if data.is_array() {
            let entries: Vec<FileItem> = serde_json::from_value(data)?;
            let complete = entries.len() < per_page;
            return Ok((entries, complete));
        }
        let content = data
            .get("content")
            .and_then(serde_json::Value::as_array)
            .cloned()
            .or_else(|| {
                (data.get("total").and_then(serde_json::Value::as_u64) == Some(0)).then(Vec::new)
            })
            .ok_or("OpenList returned an invalid directory listing")?;
        let total = data.get("total").and_then(serde_json::Value::as_u64);
        let complete = total.is_some_and(|total| total <= content.len() as u64);
        Ok((
            serde_json::from_value(serde_json::Value::Array(content))?,
            complete,
        ))
    }

    async fn fs_list_inner(
        &self,
        path: &str,
        refresh: bool,
        require_complete_listing: bool,
    ) -> Result<Vec<FileItem>, Box<dyn std::error::Error + Send + Sync>> {
        let url = format!("{}/api/fs/list", self.host.trim_end_matches('/'));
        let body = serde_json::json!({
            "path": path,
            "page": 1,
            "per_page": 0,
            "refresh": refresh
        });

        let res = self
            .client
            .post(&url)
            .headers(self.authorization_headers().await?)
            .json(&body)
            .send()
            .await?;

        let status = res.status();
        let text = res.text().await?;
        if !status.is_success() {
            return Err(format!("fs_list failed: {}, body: {}", status, text).into());
        }

        // The response might contain {"data": {"content": [...]}} or {"data": [...]}
        // We parse as serde_json::Value first to handle both gracefully
        let val: OpenListAPIResponse<serde_json::Value> = serde_json::from_str(&text)?;
        if val.code != 200 {
            return Err(format!("fs_list API error: {}", val.message).into());
        }

        if let Some(data) = val.data {
            if data.is_array() {
                return Ok(serde_json::from_value(data)?);
            }
            if let Some(content) = data.get("content") {
                let total = data.get("total").and_then(serde_json::Value::as_u64);
                if let Some(entries) = content.as_array() {
                    if require_complete_listing
                        && total.is_some_and(|total| total != entries.len() as u64)
                    {
                        return Err("Incomplete OpenList directory listing".into());
                    }
                    return Ok(serde_json::from_value(content.clone())?);
                }
                if content.is_null() && total == Some(0) {
                    return Ok(Vec::new());
                }
            }
        }
        if require_complete_listing {
            return Err("OpenList did not return a verifiable directory listing".into());
        }
        Ok(Vec::new())
    }

    pub async fn fs_get(
        &self,
        path: &str,
    ) -> Result<FileInfo, Box<dyn std::error::Error + Send + Sync>> {
        let url = format!("{}/api/fs/get", self.host.trim_end_matches('/'));
        let body = serde_json::json!({ "path": path });

        let res = self
            .client
            .post(&url)
            .headers(self.authorization_headers().await?)
            .json(&body)
            .send()
            .await?;

        let status = res.status();
        let text = res.text().await?;
        if !status.is_success() {
            return Err(format!("fs_get failed: {}, body: {}", status, text).into());
        }

        let resp: OpenListAPIResponse<FileInfo> = serde_json::from_str(&text)?;
        if resp.code != 200 {
            return Err(format!("fs_get API error: {}", resp.message).into());
        }

        resp.data.ok_or_else(|| "No file info in response".into())
    }

    pub async fn storage_list(
        &self,
    ) -> Result<Vec<StorageInfo>, Box<dyn std::error::Error + Send + Sync>> {
        let url = format!("{}/api/admin/storage/list", self.host.trim_end_matches('/'));

        let res = self
            .client
            .get(&url)
            .headers(self.authorization_headers().await?)
            .send()
            .await?;

        let status = res.status();
        let text = res.text().await?;
        if !status.is_success() {
            return Err(format!("storage_list failed: {}, body: {}", status, text).into());
        }

        let val: OpenListAPIResponse<serde_json::Value> = serde_json::from_str(&text)?;
        if val.code != 200 {
            return Err(format!("storage_list API error: {}", val.message).into());
        }

        if let Some(data) = val.data {
            if data.is_array() {
                let items: Vec<StorageInfo> = serde_json::from_value(data)?;
                return Ok(items);
            } else if let Some(content) = data.get("content") {
                if content.is_array() {
                    let items: Vec<StorageInfo> = serde_json::from_value(content.clone())?;
                    return Ok(items);
                }
            }
        }

        Ok(vec![])
    }

    pub async fn get_offline_download_tools(
        &self,
    ) -> Result<Vec<String>, Box<dyn std::error::Error + Send + Sync>> {
        let url = format!(
            "{}/api/public/offline_download_tools",
            self.host.trim_end_matches('/')
        );

        let res = self
            .client
            .get(&url)
            .headers(self.authorization_headers().await?)
            .send()
            .await?;

        let status = res.status();
        let text = res.text().await?;
        if !status.is_success() {
            return Err(format!(
                "get_offline_download_tools failed: {}, body: {}",
                status, text
            )
            .into());
        }

        let resp: OpenListAPIResponse<Vec<String>> = serde_json::from_str(&text)?;
        if resp.code != 200 {
            return Err(format!("get_offline_download_tools API error: {}", resp.message).into());
        }

        Ok(resp.data.unwrap_or_default())
    }

    pub async fn add_offline_download(
        &self,
        urls: Vec<String>,
        tool: &str,
        path: &str,
    ) -> Result<Option<String>, Box<dyn std::error::Error + Send + Sync>> {
        let url = format!(
            "{}/api/fs/add_offline_download",
            self.host.trim_end_matches('/')
        );
        let body = serde_json::json!({
            "urls": urls,
            "tool": tool,
            "path": path,
            "delete_policy": "0"
        });

        let res = self
            .client
            .post(&url)
            .headers(self.authorization_headers().await?)
            .json(&body)
            .send()
            .await;
        let res = match res {
            Ok(res) => res,
            Err(_) => return Ok(None),
        };

        let status = res.status();
        let text = match res.text().await {
            Ok(text) => text,
            Err(_) => return Ok(None),
        };
        if !status.is_success() {
            return Ok(None);
        }

        let resp: OpenListAPIResponse<serde_json::Value> = match serde_json::from_str(&text) {
            Ok(resp) => resp,
            Err(_) => return Ok(None),
        };
        if resp.code != 200 {
            return Ok(None);
        }

        let task_id = resp
            .data
            .as_ref()
            .and_then(|data| data.get("tasks"))
            .and_then(serde_json::Value::as_array)
            .and_then(|tasks| tasks.first())
            .and_then(|task| task.get("id"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned);
        Ok(task_id)
    }

    pub async fn get_offline_download_task_info(
        &self,
        task_id: &str,
    ) -> Result<Option<TaskInfo>, Box<dyn std::error::Error + Send + Sync>> {
        let url = format!(
            "{}/api/task/offline_download/info",
            self.host.trim_end_matches('/')
        );
        let response = self
            .client
            .post(url)
            .query(&[("tid", task_id)])
            .headers(self.authorization_headers().await?)
            .send()
            .await?;
        let status = response.status();
        let text = response.text().await?;
        if !status.is_success() {
            return Err(format!("task info HTTP {}", status).into());
        }
        let response: OpenListAPIResponse<serde_json::Value> = serde_json::from_str(&text)?;
        if response.code == 404 {
            return Ok(None);
        }
        if response.code != 200 {
            return Err(format!("task info API error {}", response.code).into());
        }
        let data = response.data.unwrap_or_default();
        let task = data
            .get("tasks")
            .and_then(serde_json::Value::as_array)
            .and_then(|tasks| tasks.first())
            .cloned()
            .or_else(|| data.as_array().and_then(|tasks| tasks.first()).cloned())
            .or_else(|| {
                (data.get("id").and_then(serde_json::Value::as_str) == Some(task_id))
                    .then(|| data.clone())
            })
            .ok_or("OpenList did not return this task")?;
        let task: TaskInfo = serde_json::from_value(task)?;
        if task.id != task_id {
            return Err("OpenList returned a different task".into());
        }
        Ok(Some(task))
    }

    pub async fn get_offline_download_undone_task(
        &self,
    ) -> Result<Vec<TaskInfo>, Box<dyn std::error::Error + Send + Sync>> {
        let url = format!(
            "{}/api/admin/task/offline_download/undone",
            self.host.trim_end_matches('/')
        );

        let res = self
            .client
            .get(&url)
            .headers(self.authorization_headers().await?)
            .send()
            .await?;

        let status = res.status();
        let text = res.text().await?;
        if !status.is_success() {
            return Err(format!(
                "get_offline_download_undone_task failed: {}, body: {}",
                status, text
            )
            .into());
        }

        let resp: OpenListAPIResponse<Vec<TaskInfo>> = serde_json::from_str(&text)?;
        if resp.code != 200 {
            return Err(format!(
                "get_offline_download_undone_task API error: {}",
                resp.message
            )
            .into());
        }

        Ok(resp.data.unwrap_or_default())
    }

    pub async fn get_offline_download_done_task(
        &self,
    ) -> Result<Vec<TaskInfo>, Box<dyn std::error::Error + Send + Sync>> {
        let url = format!(
            "{}/api/admin/task/offline_download/done",
            self.host.trim_end_matches('/')
        );

        let res = self
            .client
            .get(&url)
            .headers(self.authorization_headers().await?)
            .send()
            .await?;

        let status = res.status();
        let text = res.text().await?;
        if !status.is_success() {
            return Err(format!(
                "get_offline_download_done_task failed: {}, body: {}",
                status, text
            )
            .into());
        }

        let resp: OpenListAPIResponse<Vec<TaskInfo>> = serde_json::from_str(&text)?;
        if resp.code != 200 {
            return Err(
                format!("get_offline_download_done_task API error: {}", resp.message).into(),
            );
        }

        Ok(resp.data.unwrap_or_default())
    }

    pub async fn fs_remove(
        &self,
        dir_path: &str,
        names: Vec<String>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let url = format!("{}/api/fs/remove", self.host.trim_end_matches('/'));
        let body = serde_json::json!({
            "dir": dir_path,
            "names": names
        });

        let res = self
            .client
            .post(&url)
            .headers(self.authorization_headers().await?)
            .json(&body)
            .send()
            .await?;

        let status = res.status();
        let text = res.text().await?;
        if !status.is_success() {
            return Err(format!("fs_remove failed: {}, body: {}", status, text).into());
        }

        let resp: OpenListAPIResponse<serde_json::Value> = serde_json::from_str(&text)?;
        if resp.code != 200 {
            return Err(format!("fs_remove API error: {}", resp.message).into());
        }

        Ok(())
    }

    pub async fn fs_mkdir(
        &self,
        path: &str,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.fs_mutation("mkdir", serde_json::json!({"path": path}))
            .await
    }

    pub async fn fs_rename(
        &self,
        path: &str,
        name: &str,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.fs_mutation(
            "rename",
            serde_json::json!({"path": path, "name": name, "overwrite": false}),
        )
        .await
    }

    pub async fn fs_move(
        &self,
        source: &str,
        target: &str,
        name: &str,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.fs_mutation(
            "move",
            serde_json::json!({
                "src_dir": source, "dst_dir": target, "names": [name], "overwrite": false
            }),
        )
        .await
    }

    async fn fs_mutation(
        &self,
        action: &str,
        body: serde_json::Value,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let url = format!("{}/api/fs/{}", self.host.trim_end_matches('/'), action);
        let response = self
            .client
            .post(url)
            .headers(self.authorization_headers().await?)
            .json(&body)
            .send()
            .await?;
        if !response.status().is_success() {
            return Err(format!("OpenList {action} HTTP {}", response.status()).into());
        }
        let resp: OpenListAPIResponse<serde_json::Value> = response.json().await?;
        if resp.code != 200 {
            return Err(format!(
                "OpenList {action} API error {}: {}",
                resp.code, resp.message
            )
            .into());
        }
        Ok(())
    }

    pub async fn fs_put_bytes(
        &self,
        bytes: Vec<u8>,
        remote_path: &str,
        file_name: &str,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let url = format!("{}/api/fs/put", self.host.trim_end_matches('/'));

        let remote_full_path = format!(
            "{}/{}",
            remote_path.trim_end_matches('/'),
            file_name.trim_start_matches('/')
        );
        let encoded_path = percent_encoding::utf8_percent_encode(
            &remote_full_path,
            percent_encoding::NON_ALPHANUMERIC,
        )
        .to_string();

        let mut headers = self.authorization_headers().await?;
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/octet-stream"),
        );
        headers.insert("As-Task", HeaderValue::from_static("false"));
        headers.insert("File-Path", HeaderValue::from_str(&encoded_path)?);
        // Content-Length is set automatically by reqwest from the body.

        let res = self
            .client
            .put(&url)
            .headers(headers)
            .body(bytes)
            .send()
            .await?;

        let status = res.status();
        let text = res.text().await?;
        if !status.is_success() {
            return Err(format!("fs_put_bytes failed: {}, body: {}", status, text).into());
        }

        let resp: OpenListAPIResponse<serde_json::Value> = serde_json::from_str(&text)?;
        if resp.code != 200 {
            return Err(format!("fs_put_bytes API error: {}", resp.message).into());
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{OpenListConfig, SearchConfig, UserConfig};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn client_with_response(body: &'static str) -> OpenListClient {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = vec![0; 4096];
            let bytes_read = socket.read(&mut request).await.unwrap();
            let request = String::from_utf8_lossy(&request[..bytes_read]);
            assert!(request.starts_with("POST /api/fs/list "));
            assert!(request
                .to_ascii_lowercase()
                .contains("authorization: token"));

            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        });

        let config = Config {
            post_download: None,
            smartstrm: crate::config::SmartStrmConfig::default(),
            web: None,
            log_level: "INFO".into(),
            user: UserConfig {
                admin: 1,
                bot_token: "telegram".into(),
                member: vec![],
            },
            openlist: OpenListConfig {
                openlist_host: format!("http://{}", address),
                openlist_username: String::new(),
                openlist_password: String::new(),
                openlist_token: "token".into(),
                download_path: "/".into(),
                download_tool: "tool".into(),
                library_account: None,
                media_types: vec![],
            },
            pansou: None,
            proxy: None,
            search: SearchConfig::default(),
        };
        OpenListClient::new(&config, reqwest::Client::new())
    }

    #[tokio::test]
    async fn login_rejects_api_level_authentication_error() {
        let client =
            client_with_response(r#"{"code":401,"message":"unauthorized","data":null}"#).await;
        let error = client.login().await.unwrap_err().to_string();
        assert!(error.contains("unauthorized"));
    }

    #[tokio::test]
    async fn login_accepts_scoped_user_file_list_response() {
        let client =
            client_with_response(r#"{"code":200,"message":"success","data":{"content":[]}}"#).await;
        client.login().await.unwrap();
    }

    #[tokio::test]
    async fn service_account_authenticates_as_a_user_and_uses_the_returned_jwt() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            for (expected_path, response_body) in [
                (
                    "POST /api/auth/login/hash ",
                    r#"{"code":200,"message":"success","data":{"token":"user-jwt"}}"#,
                ),
                (
                    "POST /api/fs/list ",
                    r#"{"code":200,"message":"success","data":{"content":[]}}"#,
                ),
                (
                    "POST /api/auth/login/hash ",
                    r#"{"code":200,"message":"success","data":{"token":"user-jwt"}}"#,
                ),
                (
                    "POST /api/fs/list ",
                    r#"{"code":200,"message":"success","data":{"content":[]}}"#,
                ),
            ] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut buffer = [0; 4096];
                loop {
                    let count = socket.read(&mut buffer).await.unwrap();
                    assert_ne!(count, 0);
                    request.extend_from_slice(&buffer[..count]);
                    let text = String::from_utf8_lossy(&request);
                    let Some(header_end) = text.find("\r\n\r\n") else {
                        continue;
                    };
                    let content_length = text[..header_end]
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .and_then(|value| value.trim().parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    if request.len() >= header_end + 4 + content_length {
                        break;
                    }
                }
                let request = String::from_utf8(request).unwrap();
                assert!(request.starts_with(expected_path));
                if expected_path.contains("login/hash") {
                    assert!(request.contains("\"username\":\"media-search\""));
                    assert!(!request.contains("one-time-password"));
                } else {
                    assert!(request
                        .to_ascii_lowercase()
                        .contains("authorization: user-jwt"));
                }
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    response_body.len(),
                    response_body
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });

        let config = Config {
            post_download: None,
            smartstrm: crate::config::SmartStrmConfig::default(),
            web: None,
            log_level: "INFO".into(),
            user: UserConfig::default(),
            openlist: OpenListConfig {
                openlist_host: format!("http://{}", address),
                openlist_username: "media-search".into(),
                openlist_password: "one-time-password".into(),
                openlist_token: String::new(),
                download_path: "/".into(),
                download_tool: "115 Open".into(),
                library_account: None,
                media_types: vec![],
            },
            pansou: None,
            proxy: None,
            search: SearchConfig::default(),
        };
        let client = OpenListClient::new(&config, reqwest::Client::new());
        client.login().await.unwrap();
        assert_eq!(*client.token.read().await, "user-jwt");
        assert!(client.last_token_at.lock().await.is_some());
        *client.last_token_at.lock().await =
            Some(Instant::now() - Duration::from_secs(25 * 60 * 60));
        client.fs_list("/").await.unwrap();
        assert!(client.last_token_at.lock().await.unwrap().elapsed() < Duration::from_secs(5));
    }
}
