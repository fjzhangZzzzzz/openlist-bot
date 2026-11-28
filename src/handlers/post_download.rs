use crate::{
    api::openlist::{OpenListClient, TaskInfo},
    config::{PostDownloadConfig, SmartStrmConfig},
    utils::path_is_within,
};
use reqwest::header::HeaderValue;
use std::{collections::BTreeSet, path::Path, time::Duration};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::time::{sleep, timeout};
use tracing::info;
use url::Url;

const SMARTSTRM_TIMEOUT: Duration = Duration::from_secs(600);

impl PostDownloadConfig {
    fn emby_endpoint(&self) -> Result<Url, &'static str> {
        let base = Url::parse(self.emby_url.trim()).map_err(|_| "Invalid Emby URL")?;
        if !matches!(base.scheme(), "http" | "https")
            || base.host_str().is_none()
            || !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
        {
            return Err("Invalid Emby base URL");
        }
        let base = base.as_str().trim_end_matches('/');
        let path = if base.ends_with("/emby") {
            "/Library/Refresh"
        } else {
            "/emby/Library/Refresh"
        };
        Url::parse(&format!("{base}{path}")).map_err(|_| "Invalid Emby refresh endpoint")
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        if !is_absolute_openlist_path(&self.path_prefix) {
            return Err("post_download.path_prefix must be an absolute OpenList path");
        }
        if self.organize_by_code && self.path_prefix.trim_end_matches('/').is_empty() {
            return Err("Number grouping requires a dedicated download directory");
        }
        if self.smartstrm_task_log.as_os_str().is_empty()
            || self.emby_api_key_file.as_os_str().is_empty()
        {
            return Err("Configure the SmartStrm task log and Emby API key file");
        }
        self.emby_endpoint()?;
        Ok(())
    }

    pub fn download_path<'a>(&self, task: &'a TaskInfo) -> Option<&'a str> {
        let (_, path) = super::offline_download::parse_download_name(&task.name)?;
        let path = if path == "/" {
            path
        } else {
            path.trim_end_matches('/')
        };
        self.contains(path).then_some(path)
    }

    pub fn contains(&self, path: &str) -> bool {
        is_absolute_openlist_path(path) && path_is_within(path, &self.path_prefix)
    }
}

fn is_absolute_openlist_path(path: &str) -> bool {
    path.starts_with('/')
        && !path.chars().any(char::is_control)
        && !path.split('/').any(|part| part == "." || part == "..")
}

#[derive(Default)]
struct TaskRun {
    active: bool,
    generated: bool,
    failed: bool,
}

impl TaskRun {
    fn observe(&mut self, line: &str, task: &str) -> Option<Result<(), &'static str>> {
        let line = line.get(15..)?.trim();
        if line.strip_prefix("开始任务: ") == Some(task) {
            *self = Self {
                active: true,
                ..Self::default()
            };
        }
        if !self.active {
            return None;
        }
        if line.starts_with("【生成文件完成】") {
            self.generated = true;
            self.failed = !line.ends_with("读取目录失败 0 个");
        }
        if line == "任务完成" || line.starts_with("任务失败") || line.starts_with("任务取消")
        {
            self.active = false;
            return Some(if line == "任务完成" && self.generated && !self.failed {
                Ok(())
            } else {
                Err("SmartStrm task finished without a successful generation summary")
            });
        }
        None
    }
}

struct TaskLog {
    reader: BufReader<tokio::fs::File>,
    run: TaskRun,
    partial: Vec<u8>,
}

impl TaskLog {
    async fn open(path: &Path, task: &str) -> Result<Self, &'static str> {
        let file = tokio::fs::File::open(path)
            .await
            .map_err(|_| "Cannot open SmartStrm task log")?;
        let mut log = Self {
            reader: BufReader::new(file),
            run: TaskRun::default(),
            partial: Vec::new(),
        };
        log.read_updates(task).await?;
        Ok(log)
    }

    async fn read_updates(
        &mut self,
        task: &str,
    ) -> Result<Option<Result<(), &'static str>>, &'static str> {
        let mut outcome = None;
        loop {
            let bytes = self
                .reader
                .read_until(b'\n', &mut self.partial)
                .await
                .map_err(|_| "Cannot read SmartStrm task log")?;
            if bytes == 0 || !self.partial.ends_with(b"\n") {
                return Ok(outcome);
            }
            if let Ok(line) = std::str::from_utf8(&self.partial) {
                if let Some(result) = self.run.observe(line, task) {
                    outcome = Some(result);
                }
            }
            self.partial.clear();
        }
    }

    async fn wait_until_idle(&mut self, task: &str) -> Result<(), &'static str> {
        timeout(SMARTSTRM_TIMEOUT, async {
            while self.run.active || !self.partial.is_empty() {
                sleep(Duration::from_secs(1)).await;
                self.read_updates(task).await?;
            }
            Ok(())
        })
        .await
        .map_err(|_| "Existing SmartStrm task did not become idle")?
    }

    async fn wait_for_run(&mut self, task: &str) -> Result<(), &'static str> {
        timeout(SMARTSTRM_TIMEOUT, async {
            loop {
                if let Some(result) = self.read_updates(task).await? {
                    return result;
                }
                sleep(Duration::from_millis(500)).await;
            }
        })
        .await
        .map_err(|_| "Timed out waiting for SmartStrm task completion")?
    }
}

pub async fn refresh(
    openlist: &OpenListClient,
    webhook_client: &reqwest::Client,
    smartstrm: &SmartStrmConfig,
    config: &PostDownloadConfig,
    paths: &BTreeSet<String>,
    downloads: &[super::organize_downloads::Download],
) -> Result<(), String> {
    if !smartstrm.enabled || paths.is_empty() || paths.iter().any(|path| !config.contains(path)) {
        return Err(
            "Enable SmartStrm and select a download path within post_download.path_prefix".into(),
        );
    }
    let endpoint = config.emby_endpoint()?;
    let key = tokio::fs::read_to_string(&config.emby_api_key_file)
        .await
        .map_err(|_| "Cannot read Emby API key file")?;
    let mut token = HeaderValue::from_str(key.trim()).map_err(|_| "Invalid Emby API key")?;
    if token.is_empty() {
        return Err("Emby API key is empty".into());
    }
    token.set_sensitive(true);
    let (_, task) = smartstrm.target()?;
    let mut log = TaskLog::open(&config.smartstrm_task_log, &task).await?;
    log.wait_until_idle(&task).await?;
    let removed = if config.organize_by_code && !downloads.is_empty() {
        super::organize_downloads::organize(openlist, &config.path_prefix, downloads, None, true)
            .await?
    } else {
        BTreeSet::new()
    };
    for path in paths.iter().filter(|path| !removed.contains(*path)) {
        openlist
            .fs_list_refresh(path)
            .await
            .map_err(|_| "OpenList download directory refresh failed")?;
    }
    info!(
        directories = paths.len(),
        "Post-download OpenList refresh completed"
    );

    log.read_updates(&task).await?;
    log.wait_until_idle(&task).await?;
    super::smartstrm::trigger(webhook_client, smartstrm).await?;
    log.wait_for_run(&task).await?;
    info!("Post-download SmartStrm generation completed");

    let response = webhook_client
        .post(endpoint)
        .header("X-Emby-Token", token)
        .header(reqwest::header::CONTENT_LENGTH, "0")
        .send()
        .await
        .map_err(|error| format!("Emby refresh request failed: {}", error.without_url()))?;
    if response.status() != reqwest::StatusCode::NO_CONTENT {
        return Err(format!(
            "Emby refresh returned HTTP {} instead of 204",
            response.status().as_u16()
        ));
    }
    info!("Post-download Emby library scan accepted");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use axum::{http::HeaderMap, routing::post, Json, Router};
    use serde_json::{json, Value};
    use std::sync::atomic::{AtomicU8, Ordering};
    use std::sync::Arc;
    use tokio::{io::AsyncWriteExt, net::TcpListener};

    const START: &str = "11-28 00:00:00 开始任务: 115\n";
    const FINISH: &str =
        "11-28 00:00:01 【生成文件完成】 生成 1 个，读取目录失败 0 个\n11-28 00:00:01 任务完成\n";

    #[tokio::test]
    async fn refresh_waits_for_a_new_smartstrm_run_before_calling_emby() {
        let fixture = std::env::temp_dir().join(format!("openlist-bot-{}", rand::random::<u64>()));
        tokio::fs::create_dir(&fixture).await.unwrap();
        let log = fixture.join("115.log");
        let key = fixture.join("emby.key");
        tokio::fs::write(&log, format!("{START}{FINISH}"))
            .await
            .unwrap();
        tokio::fs::write(&key, "test-key\n").await.unwrap();
        let stage = Arc::new(AtomicU8::new(0));
        let openlist_stage = stage.clone();
        let smartstrm_stage = stage.clone();
        let emby_stage = stage.clone();
        let task_log = log.clone();
        let routes = Router::new()
            .route(
                "/api/fs/list",
                post(
                    move |headers: HeaderMap, Json(body): Json<Value>| async move {
                        assert_eq!(headers["Authorization"], "openlist-key");
                        assert_eq!(body["path"], "/media/115");
                        assert_eq!(body["refresh"], true);
                        assert_eq!(openlist_stage.swap(1, Ordering::SeqCst), 0);
                        Json(json!({"code":200,"message":"success","data":{"content":[]}}))
                    },
                ),
            )
            .route(
                "/webhook/test",
                post(move |Json(body): Json<Value>| async move {
                    assert_eq!(body, json!({"event":"a_task","task":{"name":"115"}}));
                    assert_eq!(smartstrm_stage.swap(2, Ordering::SeqCst), 1);
                    tokio::spawn(async move {
                        let mut output = tokio::fs::OpenOptions::new()
                            .append(true)
                            .open(task_log)
                            .await
                            .unwrap();
                        output.write_all(START.as_bytes()).await.unwrap();
                        output.flush().await.unwrap();
                        sleep(Duration::from_millis(600)).await;
                        assert_eq!(smartstrm_stage.swap(3, Ordering::SeqCst), 2);
                        output.write_all(FINISH.as_bytes()).await.unwrap();
                        output.flush().await.unwrap();
                    });
                    Json(json!({"success":true}))
                }),
            )
            .route(
                "/emby/Library/Refresh",
                post(move |headers: HeaderMap| async move {
                    assert_eq!(headers["X-Emby-Token"], "test-key");
                    assert_eq!(emby_stage.swap(4, Ordering::SeqCst), 3);
                    reqwest::StatusCode::NO_CONTENT
                }),
            );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
        let config: Config = serde_yaml::from_str(&format!(
            "openlist:\n  openlist_host: {base}\n  openlist_token: openlist-key\n"
        ))
        .unwrap();
        let client = reqwest::Client::new();
        let result = timeout(
            Duration::from_secs(5),
            refresh(
                &OpenListClient::new(&config, client.clone()),
                &client,
                &SmartStrmConfig {
                    enabled: true,
                    webhook_url: format!("{base}/webhook/test?task=115"),
                },
                &PostDownloadConfig {
                    organize_by_code: false,
                    path_prefix: "/media".into(),
                    smartstrm_task_log: log,
                    emby_url: base,
                    emby_api_key_file: key,
                },
                &["/media/115".into()].into_iter().collect(),
                &[],
            ),
        )
        .await;
        server.abort();
        tokio::fs::remove_dir_all(&fixture).await.unwrap();
        result.unwrap().unwrap();
        assert_eq!(stage.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn task_log_requires_the_named_run_and_a_successful_generation_summary() {
        let mut run = TaskRun::default();
        assert!(run
            .observe("11-28 00:00:00 开始任务: other", "115")
            .is_none());
        assert!(run.observe("11-28 00:00:01 任务完成", "115").is_none());
        run.observe(START, "115");
        run.observe("11-28 00:00:04 【生成文件完成】 读取目录失败 2 个", "115");
        assert!(run
            .observe("11-28 00:00:05 任务完成", "115")
            .unwrap()
            .is_err());
        run.observe(START, "115");
        assert!(run
            .observe("11-28 00:00:10 任务完成", "115")
            .unwrap()
            .is_err());
    }
}
