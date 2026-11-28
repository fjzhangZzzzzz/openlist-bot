use crate::config::PostDownloadConfig;
use reqwest::header::HeaderValue;
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::LazyLock,
    time::Duration,
};
use tokio::time::{sleep, timeout};
use url::Url;

pub struct Emby<'a> {
    client: &'a reqwest::Client,
    base: Url,
    token: HeaderValue,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ScheduledTask {
    key: Option<String>,
    state: String,
    last_execution_result: Option<Execution>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Execution {
    start_time_utc: String,
    status: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct User {
    id: String,
    policy: Policy,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Policy {
    is_administrator: bool,
    is_disabled: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Library {
    item_id: String,
    collection_type: Option<String>,
    locations: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ItemPage {
    items: Vec<Movie>,
    total_record_count: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Movie {
    id: String,
    path: Option<String>,
    provider_ids: Option<BTreeMap<String, Option<String>>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct MovieDetail {
    media_sources: Option<Vec<serde_json::Value>>,
}

impl MovieDetail {
    fn version_count(&self) -> usize {
        self.media_sources.as_ref().map_or(0, Vec::len)
    }
}

impl<'a> Emby<'a> {
    pub async fn new(
        client: &'a reqwest::Client,
        config: &PostDownloadConfig,
    ) -> Result<Self, String> {
        let key = tokio::fs::read_to_string(&config.emby_api_key_file)
            .await
            .map_err(|_| "Cannot read Emby API key file")?;
        let mut token = HeaderValue::from_str(key.trim()).map_err(|_| "Invalid Emby API key")?;
        if token.is_empty() {
            return Err("Emby API key is empty".into());
        }
        token.set_sensitive(true);
        Ok(Self {
            client,
            base: config.emby_api_base()?,
            token,
        })
    }

    fn url(&self, path: &str) -> Url {
        self.base.join(path).expect("valid Emby API path")
    }

    async fn get<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<T, String> {
        let response = self
            .client
            .get(self.url(path))
            .query(query)
            .header("X-Emby-Token", self.token.clone())
            .send()
            .await
            .map_err(|error| format!("Emby query failed: {}", error.without_url()))?;
        if !response.status().is_success() {
            return Err(format!(
                "Emby query returned HTTP {}",
                response.status().as_u16()
            ));
        }
        response
            .json()
            .await
            .map_err(|_| format!("Could not read Emby {path} response"))
    }

    async fn post(&self, path: &str, query: &[(&str, &str)]) -> Result<(), String> {
        let response = self
            .client
            .post(self.url(path))
            .query(query)
            .header("X-Emby-Token", self.token.clone())
            .header(reqwest::header::CONTENT_LENGTH, "0")
            .send()
            .await
            .map_err(|error| format!("Emby request failed: {}", error.without_url()))?;
        if response.status() != reqwest::StatusCode::NO_CONTENT {
            return Err(format!(
                "Emby request returned HTTP {} instead of 204",
                response.status().as_u16()
            ));
        }
        Ok(())
    }

    async fn scan_status(&self) -> Result<ScheduledTask, String> {
        let tasks: Vec<ScheduledTask> = self.get("ScheduledTasks", &[]).await?;
        tasks
            .into_iter()
            .find(|task| task.key.as_deref() == Some("RefreshLibrary"))
            .ok_or_else(|| "Emby did not return its library scan task".into())
    }

    pub async fn scan(&self, wait: bool) -> Result<(), String> {
        if !wait {
            return self.post("Library/Refresh", &[]).await;
        }
        timeout(Duration::from_secs(600), async {
            let before = loop {
                let task = self.scan_status().await?;
                if task.state == "Idle" {
                    break task
                        .last_execution_result
                        .map(|result| result.start_time_utc);
                }
                sleep(Duration::from_secs(2)).await;
            };
            self.post("Library/Refresh", &[]).await?;
            loop {
                let task = self.scan_status().await?;
                if let Some(result) = task.last_execution_result {
                    if task.state == "Idle" && Some(&result.start_time_utc) != before.as_ref() {
                        return if result.status == "Completed" {
                            Ok(())
                        } else {
                            Err(format!("Emby library scan ended with {}", result.status))
                        };
                    }
                }
                sleep(Duration::from_secs(2)).await;
            }
        })
        .await
        .map_err(|_| "Timed out waiting for the Emby library scan")?
    }

    async fn movies(
        &self,
        library: &str,
        listing: &str,
        root: &Path,
        codes: &BTreeSet<String>,
    ) -> Result<BTreeMap<String, Vec<Movie>>, String> {
        let mut offset = 0;
        let mut groups: BTreeMap<String, Vec<Movie>> = BTreeMap::new();
        loop {
            let page: ItemPage = self
                .get(
                    listing,
                    &[
                        ("ParentId", library),
                        ("Recursive", "true"),
                        ("IncludeItemTypes", "Movie"),
                        ("Fields", "Path,ProviderIds"),
                        ("EnableTotalRecordCount", "true"),
                        ("Limit", "250"),
                        ("StartIndex", &offset.to_string()),
                    ],
                )
                .await?;
            if page.items.is_empty() {
                break;
            }
            offset += page.items.len();
            for item in page.items {
                if let Some(code) = catalog_code(&item, root) {
                    if codes.contains(&code) {
                        groups.entry(code).or_default().push(item);
                    }
                }
            }
            if offset >= page.total_record_count {
                break;
            }
        }
        Ok(groups)
    }

    async fn detail(&self, listing: &str, id: &str) -> Result<MovieDetail, String> {
        validate_id(id)?;
        self.get(&format!("{listing}/{id}"), &[]).await
    }

    pub async fn group(&self, root: &str, codes: &BTreeSet<String>) -> Result<(), String> {
        let root = Path::new(root);
        let libraries: Vec<Library> = self.get("Library/VirtualFolders", &[]).await?;
        let mut libraries = libraries.iter().filter(|lib| {
            lib.collection_type.as_deref() == Some("movies")
                && lib.locations.iter().any(|loc| root.starts_with(loc))
        });
        let library = libraries
            .next()
            .ok_or("No Emby movie library matches emby_merge_root")?;
        if libraries.next().is_some() {
            return Err("More than one Emby movie library matches emby_merge_root".into());
        }
        let admins: Vec<User> = self.get("Users", &[]).await?;
        let admin = admins
            .iter()
            .find(|user| user.policy.is_administrator && !user.policy.is_disabled)
            .ok_or("No enabled Emby administrator for the library view")?;
        validate_id(&admin.id)?;
        let view = format!("Users/{}/Items", admin.id);
        let mut visible = self.movies(&library.item_id, &view, root, codes).await?;
        visible.retain(|_, items| items.len() > 1);
        if visible.is_empty() {
            return Ok(());
        }
        let raw = self.movies(&library.item_id, "Items", root, codes).await?;
        let mut merged = BTreeMap::new();
        for (code, entries) in &visible {
            let Some(all) = raw.get(code) else { continue };
            let mut roots = Vec::new();
            for item in entries {
                let detail = self.detail(&view, &item.id).await?;
                roots.push((&item.id, detail.version_count()));
            }
            if !safe_to_merge(root, code, all, &roots) {
                tracing::warn!(catalog_number = code, "Skipped ambiguous Emby versions");
                continue;
            }
            roots.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(right.0)));
            let ids = roots
                .into_iter()
                .map(|(id, _)| id.as_str())
                .collect::<Vec<_>>()
                .join(",");
            self.post("Videos/MergeVersions", &[("Ids", &ids)]).await?;
            merged.insert(code.clone(), all.len());
        }
        if merged.is_empty() {
            return Ok(());
        }
        let result = self
            .movies(
                &library.item_id,
                &view,
                root,
                &merged.keys().cloned().collect(),
            )
            .await?;
        for (code, count) in &merged {
            let items = result
                .get(code)
                .ok_or("Merged Emby title was missing from the user view")?;
            if items.len() != 1 || self.detail(&view, &items[0].id).await?.version_count() != *count
            {
                return Err("Emby did not confirm one poster with all playback versions".into());
            }
        }
        tracing::info!(titles = merged.len(), "Emby version grouping verified");
        Ok(())
    }
}

fn validate_id(id: &str) -> Result<(), &'static str> {
    if id.is_empty()
        || !id
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == b'-')
    {
        return Err("Invalid Emby item or user ID");
    }
    Ok(())
}

fn file_stem<'a>(item: &'a Movie, root: &Path) -> Option<(&'a str, &'a Path)> {
    let path = Path::new(item.path.as_deref()?);
    if !path.starts_with(root) || !path.extension()?.to_str()?.eq_ignore_ascii_case("strm") {
        return None;
    }
    let stem = path.file_stem()?.to_str()?;
    let stem = stem
        .rsplit_once(".(")
        .filter(|(_, suffix)| suffix.ends_with(')'))
        .map_or(stem, |(base, _)| base);
    Some((stem, path))
}

fn catalog_code(item: &Movie, root: &Path) -> Option<String> {
    let (stem, _) = file_stem(item, root)?;
    super::organize_downloads::number(stem)
        .map(|(code, _)| code)
        .or_else(|| {
            // Historic files may omit the hyphen in a simple leading catalog number.
            static COMPACT: LazyLock<regex::Regex> = LazyLock::new(|| {
                regex::Regex::new(r"(?i)^([A-Z]{2,10})([0-9]{3,5})(?:$|[^A-Z0-9])").unwrap()
            });
            let found = COMPACT.captures(stem)?;
            Some(format!("{}-{}", found[1].to_ascii_uppercase(), &found[2]))
        })
}

fn safe_to_merge(root: &Path, code: &str, all: &[Movie], visible: &[(&String, usize)]) -> bool {
    static PART: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?i)[ ._-](?:(?:cd|disc|disk|part|pt)[ ._-]*[0-9]+|[ABD])$").unwrap()
    });
    if all.len() > 8
        || visible.iter().any(|(_, count)| *count == 0)
        || visible.iter().map(|(_, count)| count).sum::<usize>() != all.len()
        || !visible
            .iter()
            .all(|(id, _)| all.iter().any(|item| &item.id == *id))
    {
        return false;
    }

    let mut providers = BTreeMap::new();
    let mut sets = Vec::new();
    let mut canonical = false;
    let mut paths = BTreeSet::new();
    let prefix = format!("{code} - ");
    for item in all {
        let Some((stem, path)) = file_stem(item, root) else {
            return false;
        };
        if PART.is_match(stem) || !paths.insert(path) {
            return false;
        }
        canonical |= path.parent().is_some_and(|folder| {
            folder.parent() == Some(root)
                && folder
                    .file_name()
                    .is_some_and(|name| name.eq_ignore_ascii_case(code))
        }) && stem
            .get(..prefix.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(&prefix));
        let mut set = BTreeSet::new();
        for (name, id) in item.provider_ids.iter().flatten() {
            let Some(id) = id
                .as_deref()
                .filter(|id| !id.trim().is_empty() && !matches!(*id, "0" | "tt0000000"))
            else {
                continue;
            };
            let provider = name.to_ascii_lowercase();
            let id = id.to_ascii_lowercase();
            if providers
                .insert(provider.clone(), id.clone())
                .is_some_and(|old| old != id)
            {
                return false;
            }
            set.insert((provider, id));
        }
        sets.push(set);
    }
    let shared = sets.first().is_some_and(|first| {
        first
            .iter()
            .any(|id| sets.iter().all(|set| set.contains(id)))
    });
    shared || (canonical && visible.iter().any(|(_, count)| *count > 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unrelated_scheduled_tasks_can_omit_the_key() {
        let tasks: Vec<ScheduledTask> = serde_json::from_str(r#"[{"State":"Idle"},{"Key":"RefreshLibrary","State":"Idle","LastExecutionResult":{"StartTimeUtc":"2026-11-28T05:00:00Z","Status":"Completed"}}]"#).unwrap();
        assert!(tasks[0].key.is_none());
        assert_eq!(tasks[1].key.as_deref(), Some("RefreshLibrary"));
    }

    #[test]
    fn can_append_canonical_download_to_an_existing_group_without_matching_metadata_yet() {
        let root = Path::new("/movies/115");
        let first = Movie {
            id: "1".into(),
            path: Some("/movies/storage/old-a/ABC-123 - 4K.(mp4).strm".into()),
            provider_ids: Some(BTreeMap::from([("tmdb".into(), Some("123".into()))])),
        };
        let second = Movie {
            id: "2".into(),
            path: Some("/movies/storage/old-b/ABC-123 - 1080p.(mp4).strm".into()),
            provider_ids: Some(BTreeMap::from([("Tmdb".into(), Some("123".into()))])),
        };
        let incoming = Movie {
            id: "3".into(),
            path: Some("/movies/storage/ABC-123/ABC-123 - 720p.(mp4).strm".into()),
            provider_ids: None,
        };
        let mut all = [first, second, incoming];
        let old = "1".to_owned();
        let new = "3".to_owned();
        let visible = [(&old, 2), (&new, 1)];
        assert!(safe_to_merge(root, "ABC-123", &all, &visible));
        assert!(!safe_to_merge(
            root,
            "ABC-123",
            &all,
            &[(&old, 1), (&new, 1)]
        ));
        assert_eq!(catalog_code(&all[2], root).as_deref(), Some("ABC-123"));
        assert!(catalog_code(&all[2], Path::new("/movies/11")).is_none());
        all[2].provider_ids = Some(BTreeMap::from([("tmdb".into(), Some("999".into()))]));
        assert!(!safe_to_merge(root, "ABC-123", &all, &visible));
        all[2].provider_ids = None;
        all[2].path = Some("/movies/storage/ABC-123/ABC-123 - part2.(mp4).strm".into());
        assert!(!safe_to_merge(root, "ABC-123", &all, &visible));
    }
}
