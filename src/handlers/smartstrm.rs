//! Download completion tracking and SmartStrm's a_task webhook protocol.
use crate::{api::openlist::TaskInfo, config::SmartStrmConfig};
use serde_json::{json, Value};
use std::collections::HashMap;
use url::Url;

/// Keep outcomes for this process lifetime: temporary omissions from OpenList's
/// completed list must not turn old tasks into new completions.
#[derive(Default)]
pub struct CompletionTracker {
    initialized: bool,
    seen: HashMap<String, bool>,
}
impl CompletionTracker {
    pub fn observe<'a>(&mut self, tasks: &'a [TaskInfo]) -> Vec<&'a TaskInfo> {
        let mut new = Vec::new();
        for task in tasks {
            let success = task.succeeded();
            let previous = self.seen.insert(task.id.clone(), success);
            if self.initialized && (previous.is_none() || previous == Some(false) && success) {
                new.push(task);
            }
        }
        if !self.initialized {
            tracing::info!(
                "Completed task monitor initialized with {} existing items",
                self.seen.len()
            );
        }
        self.initialized = true;
        new
    }
}

impl SmartStrmConfig {
    pub fn target(&self) -> Result<(Url, String), &'static str> {
        let mut url = Url::parse(self.webhook_url.trim()).map_err(|_| "Webhook 地址格式无效")?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
        {
            return Err("Webhook 必须使用 HTTP(S) 地址，不能包含登录凭据或片段");
        }
        let tasks: Vec<_> = url
            .query_pairs()
            .filter(|(key, _)| key == "task")
            .map(|(_, value)| value.into_owned())
            .collect();
        if tasks.len() != 1 || tasks[0].trim().is_empty() || tasks[0].len() > 128 {
            return Err("Webhook 地址需包含一个任务名，例如 ?task=115");
        }
        let task = tasks[0].trim().to_string();
        let other: Vec<_> = url
            .query_pairs()
            .filter(|(key, _)| key != "task")
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect();
        url.set_query(None);
        if !other.is_empty() {
            url.query_pairs_mut().extend_pairs(other);
        }
        Ok((url, task))
    }
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.enabled || !self.webhook_url.trim().is_empty() {
            self.target()?;
        }
        Ok(())
    }
}

/// No URL or response text enters errors: webhook paths contain credentials.
pub async fn trigger(client: &reqwest::Client, config: &SmartStrmConfig) -> Result<(), String> {
    if !config.enabled {
        return Ok(());
    }
    let (url, name) = config.target().map_err(str::to_string)?;
    let response = client
        .post(url)
        .json(&json!({"event":"a_task","task":{"name":name}}))
        .send()
        .await
        .map_err(|error| format!("Webhook 请求失败：{}", error.without_url()))?;
    if !response.status().is_success() {
        return Err(format!("Webhook 返回 HTTP {}", response.status().as_u16()));
    }
    let body: Value = response
        .json()
        .await
        .map_err(|_| "Webhook 未返回有效 JSON".to_string())?;
    if body.get("success").and_then(Value::as_bool) == Some(false)
        || body
            .get("code")
            .and_then(Value::as_u64)
            .is_some_and(|code| code >= 400)
        || body.get("status").and_then(Value::as_str) == Some("error")
        || body
            .get("error")
            .is_some_and(|error| !error.is_null() && error != false && error != "")
    {
        return Err("SmartStrm 拒绝了任务，请检查任务名称及 SmartStrm 日志".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn task(id: &str, error: Option<&str>) -> TaskInfo {
        TaskInfo {
            id: id.into(),
            name: id.into(),
            status: None,
            state: None,
            start_time: None,
            progress: 100.0,
            total_bytes: 0,
            error: error.map(str::to_string),
        }
    }
    #[test]
    fn completion_baseline_deduplication_and_successful_retry() {
        let mut tracker = CompletionTracker::default();
        assert!(tracker.observe(&[task("old", None)]).is_empty());
        let tasks = [
            task("old", None),
            task("new", None),
            task("failed", Some("error")),
        ];
        assert_eq!(
            tracker
                .observe(&tasks)
                .iter()
                .map(|task| task.id.as_str())
                .collect::<Vec<_>>(),
            ["new", "failed"]
        );
        assert!(tracker.observe(&tasks).is_empty());
        assert!(tracker.observe(&[]).is_empty());
        assert!(tracker.observe(&tasks).is_empty());
        let retry = [task("failed", None)];
        assert_eq!(tracker.observe(&retry).len(), 1);
        assert!(tracker.observe(&retry).is_empty());
    }
    #[test]
    fn validate_url_and_extract_task_without_forwarding_it() {
        let config = SmartStrmConfig {
            enabled: true,
            webhook_url: "http://smartstrm:8024/webhook/secret?task=115&extra=ok".into(),
        };
        let (url, task) = config.target().unwrap();
        assert_eq!(task, "115");
        assert_eq!(url.query(), Some("extra=ok"));
        for url in [
            "ftp://host/path?task=115",
            "http://host/webhook/secret",
            "http://host/path?task=",
            "http://host/path?task=a&task=b",
            "http://user:pass@host/path?task=115",
        ] {
            assert!(SmartStrmConfig {
                enabled: true,
                webhook_url: url.into()
            }
            .validate()
            .is_err());
        }
        assert!(SmartStrmConfig::default().validate().is_ok());
    }
    #[tokio::test]
    async fn webhook_posts_protocol_checks_response_and_hides_secret() {
        use axum::{routing::post, Json, Router};
        let app = Router::new()
            .route(
                "/webhook/secret",
                post(|Json(body): Json<Value>| async move {
                    assert_eq!(body, json!({"event":"a_task","task":{"name":"115"}}));
                    Json(json!({"message":"accepted"}))
                }),
            )
            .route(
                "/reject/secret",
                post(|| async { Json(json!({"success":false})) }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::new();
        assert!(trigger(
            &client,
            &SmartStrmConfig {
                enabled: true,
                webhook_url: format!("{host}/webhook/secret?task=115")
            }
        )
        .await
        .is_ok());
        let error = trigger(
            &client,
            &SmartStrmConfig {
                enabled: true,
                webhook_url: format!("{host}/reject/secret?task=115"),
            },
        )
        .await
        .unwrap_err();
        assert!(!error.contains("secret"));
        let error = trigger(
            &client,
            &SmartStrmConfig {
                enabled: true,
                webhook_url: format!("{host}/missing/secret?task=115"),
            },
        )
        .await
        .unwrap_err();
        assert!(error.contains("404"));
        assert!(!error.contains("secret"));
        assert!(trigger(&client, &SmartStrmConfig::default()).await.is_ok());
        server.abort();
    }
}
