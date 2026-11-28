use crate::{
    api::openlist::{FileItem, OpenListClient, TaskInfo},
    utils::{is_valid_path_component, path_is_within},
};
use chrono::DateTime;
use regex::Regex;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::LazyLock,
};

static CODE_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)FC2[-_ ]+PPV[-_ ]+[0-9]{5,9}|[A-Z]{2,10}[-_][0-9]{3,5}").unwrap()
});

pub(super) fn number(name: &str) -> Option<(String, std::ops::Range<usize>)> {
    let mut result = None;
    for hit in CODE_PATTERN.find_iter(name) {
        let before = name[..hit.start()].chars().last();
        let after = name[hit.end()..].chars().next();
        if before.is_some_and(|c| c.is_ascii_alphanumeric())
            || after.is_some_and(|c| c.is_ascii_alphanumeric())
        {
            continue;
        }
        let code = hit.as_str().to_ascii_uppercase().replace(['_', ' '], "-");
        let code = code
            .split('-')
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("-");
        if result
            .as_ref()
            .is_some_and(|(previous, _)| previous != &code)
        {
            return None;
        }
        result.get_or_insert((code, hit.range()));
    }
    result
}

fn timestamp(value: Option<&str>) -> Option<i64> {
    DateTime::parse_from_rfc3339(value?)
        .ok()
        .map(|time| time.timestamp())
}

fn video(name: &str) -> Option<(&str, &str)> {
    let (stem, ext) = name.rsplit_once('.')?;
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "mp4" | "mkv" | "avi" | "mov" | "wmv" | "m4v" | "mpg" | "mpeg" | "ts" | "webm"
    )
    .then_some((stem, ext))
}

fn join(parent: &str, child: &str) -> String {
    format!("{}/{child}", parent.trim_end_matches('/'))
}

pub struct Download {
    path: String,
    code: Option<String>,
    started: Option<i64>,
}

impl Download {
    pub fn new(task: &TaskInfo, path: &str) -> Self {
        let (title, _) = super::offline_download::extract_file_info(&task.name);
        Self {
            path: path.to_owned(),
            code: number(&title).map(|(code, _)| code),
            started: timestamp(task.start_time.as_deref()),
        }
    }

    fn selects(&self, parent: &str, item: &FileItem) -> bool {
        let path = join(parent, &item.name);
        let recent = self.started.is_some_and(|start| {
            [item.created.as_deref(), item.modified.as_deref()]
                .into_iter()
                .filter_map(timestamp)
                .any(|time| time >= start)
        });
        (path_is_within(parent, &self.path) || item.is_dir && path_is_within(&self.path, &path))
            && (recent
                || self.code.as_ref().is_some_and(|code| {
                    number(&item.name).is_some_and(|(candidate, _)| &candidate == code)
                }))
    }
}

struct Move {
    source: String,
    original: String,
    target: String,
    renamed: String,
    size: i64,
}

struct Listings<'a> {
    client: &'a OpenListClient,
    dirs: BTreeMap<String, Vec<FileItem>>,
}

impl Listings<'_> {
    async fn read(&mut self, path: &str) -> Result<(), String> {
        if !self.dirs.contains_key(path) {
            // A single completion should not recursively rescan an entire cloud drive.
            if self.dirs.len() >= 64 {
                return Err("Number grouping exceeded 64 candidate directories".into());
            }
            let items = self
                .client
                .fs_list_refresh_verified(path)
                .await
                .map_err(|_| "Could not refresh an OpenList directory for number grouping")?;
            self.dirs.insert(path.into(), items);
        }
        Ok(())
    }

    async fn walk(
        &mut self,
        mut queue: VecDeque<String>,
        mut descend: impl FnMut(&str, &FileItem) -> bool,
    ) -> Result<(), String> {
        let mut visited = BTreeSet::new();
        while let Some(path) = queue.pop_front() {
            if !visited.insert(path.clone()) {
                continue;
            }
            self.read(&path).await?;
            for item in &self.dirs[&path] {
                if item.is_dir && is_valid_path_component(&item.name) && descend(&path, item) {
                    queue.push_back(join(&path, &item.name));
                }
            }
        }
        Ok(())
    }
}

#[derive(Default)]
pub struct Outcome {
    pub removed: BTreeSet<String>,
    pub codes: BTreeSet<String>,
}

pub async fn organize(
    client: &OpenListClient,
    root: &str,
    downloads: &[Download],
    requested_code: Option<&str>,
    apply: bool,
) -> Result<Outcome, String> {
    let root = root.trim_end_matches('/');
    let mut listing = Listings {
        client,
        dirs: BTreeMap::new(),
    };
    listing.read(root).await?;
    let mut codes = BTreeSet::new();
    if let Some(code) = requested_code {
        let (normalized, span) = number(code).ok_or("Invalid catalog number")?;
        if span != (0..code.len()) {
            return Err("Pass a single catalog number".into());
        }
        codes.insert(normalized);
    } else {
        let queue = downloads
            .iter()
            .map(|download| download.path.clone())
            .chain([root.to_owned()])
            .collect();
        let mut selected_folders = BTreeSet::new();
        listing
            .walk(queue, |parent, item| {
                if selected_folders
                    .iter()
                    .any(|folder: &String| path_is_within(parent, folder))
                    || downloads.iter().any(|d| d.selects(parent, item))
                {
                    selected_folders.insert(join(parent, &item.name));
                    true
                } else {
                    false
                }
            })
            .await?;
        for (parent, items) in &listing.dirs {
            for item in items {
                if !item.is_dir
                    && (selected_folders
                        .iter()
                        .any(|dir| path_is_within(parent, dir))
                        || downloads.iter().any(|d| d.selects(parent, item)))
                {
                    if let Some((code, _)) = video(&item.name).and_then(|(stem, _)| number(stem)) {
                        codes.insert(code);
                    }
                }
            }
        }
    }
    let related = listing.dirs[root]
        .iter()
        .filter(|item| {
            item.is_dir
                && is_valid_path_component(&item.name)
                && number(&item.name).is_some_and(|(code, _)| codes.contains(&code))
        })
        .map(|item| join(root, &item.name))
        .collect();
    listing.walk(related, |_, _| true).await?;

    codes.retain(|code| {
        let blocked = listing.dirs.values().any(|entries| {
            entries.iter().any(|item| {
                if item.is_dir {
                    return false;
                }
                let Some((stem, _)) = video(&item.name) else {
                    return false;
                };
                if number(stem).is_none_or(|(found, _)| &found != code) {
                    return false;
                }
                has_companions_or_parts(stem, entries)
            })
        });
        if blocked {
            tracing::warn!(
                catalog_number = code,
                "Skipped a title with split parts or companion files"
            );
        }
        !blocked
    });
    let (missing, moves) = plan(root, &listing.dirs, &codes);
    tracing::info!(
        numbers = codes.len(),
        files = moves.len(),
        apply,
        "OpenList number grouping plan"
    );
    if !apply {
        return Ok(Outcome {
            removed: BTreeSet::new(),
            codes,
        });
    }
    for path in &missing {
        client
            .fs_mkdir(path)
            .await
            .map_err(|err| format!("Number grouping mkdir failed: {err}"))?;
    }
    let mut changed = BTreeSet::new();
    for action in &moves {
        if action.original != action.renamed {
            client
                .fs_rename(&join(&action.source, &action.original), &action.renamed)
                .await
                .map_err(|err| format!("Number grouping rename failed: {err}"))?;
        }
        if action.source != action.target {
            client
                .fs_move(&action.source, &action.target, &action.renamed)
                .await
                .map_err(|err| format!("Number grouping move failed: {err}"))?;
        }
        changed.extend([action.source.clone(), action.target.clone()]);
    }
    let mut confirmed = BTreeMap::new();
    for dir in &changed {
        let items = client
            .fs_list_refresh_verified(dir)
            .await
            .map_err(|_| "Could not verify grouped files in OpenList")?;
        confirmed.insert(dir.clone(), items);
    }
    for action in &moves {
        if !confirmed[&action.target]
            .iter()
            .any(|item| !item.is_dir && item.name == action.renamed && item.size == action.size)
            || (action.source != action.target
                && confirmed[&action.source]
                    .iter()
                    .any(|item| item.name == action.renamed))
        {
            return Err("OpenList did not confirm a grouped file at its new location".into());
        }
    }
    let mut old_folders = BTreeSet::new();
    let destinations: BTreeSet<_> = moves.iter().map(|action| action.target.as_str()).collect();
    for action in &moves {
        let mut source = action.source.as_str();
        while source != root && !destinations.contains(source) {
            old_folders.insert(source);
            source = source.rsplit_once('/').expect("managed absolute path").0;
        }
    }
    let mut old_folders: Vec<_> = old_folders.into_iter().collect();
    old_folders.sort_unstable_by_key(|path| std::cmp::Reverse(path.len()));
    let mut removed = BTreeSet::new();
    for source in old_folders {
        // Force a fresh check after moves and after pruning any child directory.
        let entries = client
            .fs_list_refresh_verified(source)
            .await
            .map_err(|_| "Could not check whether an old source directory is empty")?;
        if entries.is_empty() {
            let (parent, name) = source.rsplit_once('/').expect("managed absolute path");
            client
                .fs_remove(parent, vec![name.to_owned()])
                .await
                .map_err(|_| "Could not remove an empty source directory after grouping")?;
            let siblings = client
                .fs_list_refresh_verified(parent)
                .await
                .map_err(|_| "Could not verify removal of an empty source directory")?;
            if siblings.iter().any(|item| item.name == name) {
                return Err("An empty source directory is still present in OpenList".into());
            }
            removed.insert(source.to_owned());
        }
    }
    if !moves.is_empty() {
        client
            .fs_list_refresh_verified(root)
            .await
            .map_err(|_| "Could not refresh the number grouping root")?;
    }
    tracing::info!(
        files = moves.len(),
        empty_directories_removed = removed.len(),
        "OpenList number grouping verified"
    );
    Ok(Outcome { removed, codes })
}

fn has_companions_or_parts(stem: &str, entries: &[FileItem]) -> bool {
    static PART_PATTERN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)[ ._-](?:cd|disc|disk|part|pt)[ ._-]*[0-9]+$").unwrap());
    let stem_lower = stem.to_lowercase();
    PART_PATTERN.is_match(stem)
        || entries.iter().any(|entry| {
            if entry.is_dir {
                return false;
            }
            let name = entry.name.to_lowercase();
            let Some((_, ext)) = name.rsplit_once('.') else {
                return false;
            };
            matches!(ext, "srt" | "ass" | "ssa" | "vtt" | "sub" | "idx" | "nfo")
                && (name
                    .strip_prefix(&stem_lower)
                    .is_some_and(|suffix| suffix.starts_with('.'))
                    || name == "movie.nfo")
        })
}

fn plan(
    root: &str,
    dirs: &BTreeMap<String, Vec<FileItem>>,
    codes: &BTreeSet<String>,
) -> (BTreeSet<String>, Vec<Move>) {
    let mut occupied: BTreeMap<_, BTreeSet<String>> = dirs
        .iter()
        .map(|(path, entries)| {
            (
                path.clone(),
                entries
                    .iter()
                    .map(|item| item.name.to_lowercase())
                    .collect(),
            )
        })
        .collect();
    let mut missing = BTreeSet::new();
    let mut moves = Vec::new();
    for (source, entries) in dirs {
        for item in entries
            .iter()
            .filter(|item| !item.is_dir && is_valid_path_component(&item.name))
        {
            let Some((stem, ext)) = video(&item.name) else {
                continue;
            };
            let Some((code, span)) = number(stem) else {
                continue;
            };
            if !codes.contains(&code) {
                continue;
            }
            let existing = dirs[root]
                .iter()
                .find(|entry| entry.name.eq_ignore_ascii_case(&code));
            let folder = match existing {
                Some(entry) if entry.is_dir => &entry.name,
                Some(_) => continue,
                None => &code,
            };
            let target = join(root, folder);
            let after_number = stem[span.end..].trim_matches([' ', '-', '_', '.']);
            if source == &target
                && stem.starts_with(&format!("{folder} - "))
                && !after_number.is_empty()
            {
                continue;
            }
            let label = if span.start != 0 {
                stem.to_string()
            } else if after_number.is_empty() {
                ext.to_ascii_uppercase()
            } else {
                after_number.to_owned()
            };
            let base = format!("{folder} - {label}");
            let mut renamed = format!("{base}.{ext}");
            let mut suffix = 2;
            while (renamed != item.name && occupied[source].contains(&renamed.to_lowercase()))
                || (source != &target
                    && occupied
                        .get(&target)
                        .is_some_and(|names| names.contains(&renamed.to_lowercase())))
            {
                renamed = format!("{base} ({suffix}).{ext}");
                suffix += 1;
            }
            if renamed.len() > 240 || !is_valid_path_component(&renamed) {
                continue;
            }
            if existing.is_none() {
                missing.insert(target.clone());
            }
            occupied
                .get_mut(source)
                .unwrap()
                .insert(renamed.to_lowercase());
            occupied
                .entry(target.clone())
                .or_default()
                .insert(renamed.to_lowercase());
            moves.push(Move {
                source: source.clone(),
                original: item.name.clone(),
                target,
                renamed,
                size: item.size,
            });
        }
    }
    (missing, moves)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{extract::Path, routing::post, Json, Router};
    use serde_json::{json, Value};
    use std::sync::{Arc, Mutex};

    fn item(name: &str, is_dir: bool, created: Option<&str>) -> FileItem {
        FileItem {
            name: name.into(),
            size: if is_dir { 0 } else { 1024 },
            created: created.map(str::to_owned),
            is_dir,
            modified: None,
            item_type: 0,
        }
    }

    #[test]
    fn recognizes_catalog_boundaries_and_skips_ambiguous_titles() {
        assert_eq!(number("[A] abc_123 4K").unwrap().0, "ABC-123");
        assert_eq!(number("FC2 PPV 1234567").unwrap().0, "FC2-PPV-1234567");
        assert!(number("X1ABC-123X").is_none());
        assert!(number("ABC-123 XYZ-321").is_none());
        assert!(has_companions_or_parts("ABC-123-cd1", &[]));
        assert!(has_companions_or_parts(
            "ABC-123",
            &[item("ABC-123.zh.srt", false, None)]
        ));
    }

    #[tokio::test]
    async fn automatic_grouping_preserves_colliding_versions_and_is_idempotent() {
        let recent = Some("2026-11-28T00:00:10Z");
        let original = BTreeMap::from([
            (
                "/movies".to_owned(),
                vec![
                    item("new download", true, recent),
                    item("pure download", true, recent),
                    item("ABC-123", true, None),
                    item("unrelated", true, None),
                ],
            ),
            (
                "/movies/new download".into(),
                vec![
                    item("ABC-123.mp4", false, None),
                    item("note.txt", false, None),
                ],
            ),
            (
                "/movies/pure download".into(),
                vec![item("ABC-123 - 4K.mp4", false, None)],
            ),
            (
                "/movies/ABC-123".into(),
                vec![item("ABC-123 - MP4.mp4", false, None)],
            ),
        ]);
        let inventory = Arc::new(Mutex::new(original));
        let mock_inventory = inventory.clone();
        let app = Router::new().route(
            "/api/fs/:action",
            post(
                move |Path(action): Path<String>, Json(body): Json<Value>| async move {
                    let mut dirs = mock_inventory.lock().unwrap();
                    match action.as_str() {
                        "list" => {
                            let path = body["path"].as_str().unwrap();
                            assert_eq!(body["refresh"], true);
                            Json(json!({"code":200,"message":"ok","data":{"content":dirs[path]}}))
                        }
                        "rename" => {
                            let (parent, original) =
                                body["path"].as_str().unwrap().rsplit_once('/').unwrap();
                            let name = body["name"].as_str().unwrap();
                            assert_eq!(body["overwrite"], false);
                            let entries = dirs.get_mut(parent).unwrap();
                            assert!(!entries.iter().any(|item| item.name == name));
                            entries
                                .iter_mut()
                                .find(|item| item.name == original)
                                .unwrap()
                                .name = name.into();
                            Json(json!({"code":200,"message":"ok"}))
                        }
                        "move" => {
                            let source = body["src_dir"].as_str().unwrap();
                            let target = body["dst_dir"].as_str().unwrap();
                            let name = body["names"][0].as_str().unwrap();
                            assert_eq!(body["overwrite"], false);
                            assert!(!dirs[target].iter().any(|item| item.name == name));
                            let entries = dirs.get_mut(source).unwrap();
                            let index = entries.iter().position(|item| item.name == name).unwrap();
                            let moved = entries.remove(index);
                            dirs.get_mut(target).unwrap().push(moved);
                            Json(json!({"code":200,"message":"ok"}))
                        }
                        "remove" => {
                            let parent = body["dir"].as_str().unwrap();
                            let name = body["names"][0].as_str().unwrap();
                            assert_eq!(name, "pure download");
                            assert!(dirs[&join(parent, name)].is_empty());
                            dirs.remove(&join(parent, name));
                            dirs.get_mut(parent)
                                .unwrap()
                                .retain(|item| item.name != name);
                            Json(json!({"code":200,"message":"ok"}))
                        }
                        other => panic!("Unexpected filesystem action {other}"),
                    }
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let config = serde_yaml::from_str(&format!(
            "openlist:\n  openlist_host: http://{}\n  openlist_token: test\n",
            listener.local_addr().unwrap()
        ))
        .unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = OpenListClient::new(&config, reqwest::Client::new());
        let batch = [Download {
            path: "/movies".into(),
            code: None,
            started: timestamp(Some("2026-11-28T00:00:00Z")),
        }];
        organize(&client, "/movies", &batch, None, true)
            .await
            .unwrap();
        organize(&client, "/movies", &batch, None, true)
            .await
            .unwrap();
        server.abort();
        let dirs = inventory.lock().unwrap();
        assert_eq!(dirs["/movies/new download"][0].name, "note.txt");
        assert!(!dirs.contains_key("/movies/pure download"));
        let versions: Vec<_> = dirs["/movies/ABC-123"]
            .iter()
            .map(|item| item.name.as_str())
            .collect();
        assert_eq!(
            versions,
            [
                "ABC-123 - MP4.mp4",
                "ABC-123 - MP4 (2).mp4",
                "ABC-123 - 4K.mp4"
            ]
        );
    }
}
