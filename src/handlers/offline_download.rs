use std::{collections::BTreeSet, sync::Arc};
use teloxide::prelude::*;
use teloxide::types::{InlineKeyboardButton, InlineKeyboardMarkup};
use tracing::{error, info};

use percent_encoding;

use crate::utils::{format_size, is_admin};
use crate::BotContext;
use crate::{OdStep, UserState};

pub async fn handle_download(bot: Bot, msg: Message, ctx: Arc<BotContext>) -> ResponseResult<()> {
    let chat_id = msg.chat.id;
    let user_id = msg.from().map_or(0, |user| user.id.0 as i64);
    let authorized = {
        let config = ctx.config.read().await;
        is_admin(user_id, &config)
    };
    if !authorized {
        return Ok(());
    }

    let keyboard = InlineKeyboardMarkup::new(vec![
        vec![InlineKeyboardButton::callback("➕ 新建下载任务", "od_new")],
        vec![InlineKeyboardButton::callback(
            "📋 查看任务状态",
            "od_status",
        )],
        vec![InlineKeyboardButton::callback(
            "⚙️ 下载设置",
            "cf_back_menu",
        )],
    ]);

    bot.send_message(chat_id, "📥 离线下载\n\n请选择操作:")
        .reply_markup(keyboard)
        .await?;

    Ok(())
}

pub async fn start_od_download_flow(
    bot: Bot,
    msg: Message,
    ctx: Arc<BotContext>,
    clicker_user_id: Option<i64>,
) -> ResponseResult<()> {
    let chat_id = msg.chat.id;
    let user_id = clicker_user_id.unwrap_or_else(|| msg.from().map_or(0, |u| u.id.0 as i64));

    let authorized = {
        let cfg = ctx.config.read().await;
        is_admin(user_id, &cfg)
    };
    if !authorized {
        return Ok(());
    }

    if let Err(e) = ctx.openlist.login().await {
        error!("OpenList login failed: {}", e);
        bot.send_message(chat_id, format!("登录 OpenList 失败: {}", e))
            .await?;
        return Ok(());
    }

    match ctx.openlist.get_offline_download_tools().await {
        Ok(tools) => {
            if tools.is_empty() {
                bot.send_message(chat_id, "暂无可用的离线下载工具").await?;
                return Ok(());
            }

            let mut buttons = Vec::new();
            for tool in tools {
                // Tool names travel back in callback_data; register them so an
                // unusually long/unicode tool name can't blow Telegram's 64-byte
                // callback_data limit (same class of bug as raw mount paths).
                let tool_id = crate::register_path(&ctx, &tool).await;
                buttons.push(vec![InlineKeyboardButton::callback(
                    tool.clone(),
                    format!("od_tool_{}", tool_id),
                )]);
            }

            let reply = bot
                .send_message(chat_id, "请选择下载工具:")
                .reply_markup(InlineKeyboardMarkup::new(buttons))
                .await?;

            let mut states = ctx.user_states.lock().await;
            states.insert(
                (chat_id, user_id),
                UserState::OfflineDownload {
                    step: OdStep::SelectingTool,
                    message_id: Some(reply.id),
                    tool: None,
                    path: None,
                    urls: Vec::new(),
                },
            );
        }
        Err(e) => {
            bot.send_message(chat_id, format!("获取下载工具失败: {}", e))
                .await?;
        }
    }

    Ok(())
}

pub(crate) fn parse_download_name(name: &str) -> Option<(&str, &str)> {
    name.split_once("download ")?
        .1
        .strip_suffix(')')?
        .rsplit_once(" to (")
}

pub fn extract_file_info(name: &str) -> (String, String) {
    let mut filename = "未知".to_string();
    let mut target_path = "/".to_string();

    if let Some((source, path)) = parse_download_name(name) {
        filename = source.to_string();
        target_path = path.to_string();
    } else if !name.contains("download ") {
        filename = name.to_string();
    }

    // Parse and URL-decode magnet dn (display name) parameter
    if filename.starts_with("magnet:?") {
        if let Some(dn_pos) = filename.find("dn=") {
            let dn_part = &filename[dn_pos + 3..];
            let end_pos = dn_part.find('&').unwrap_or(dn_part.len());
            let dn_val = &dn_part[..end_pos];
            if let Ok(decoded) = percent_encoding::percent_decode_str(dn_val).decode_utf8() {
                filename = decoded.to_string();
            }
        }
    }

    (filename, target_path)
}

pub async fn handle_ods(
    bot: Bot,
    msg: Message,
    ctx: Arc<BotContext>,
    page: usize,
    clicker_user_id: Option<i64>,
) -> ResponseResult<()> {
    let chat_id = msg.chat.id;
    let user_id = clicker_user_id.unwrap_or_else(|| msg.from().map_or(0, |u| u.id.0 as i64));

    let authorized = {
        let cfg = ctx.config.read().await;
        is_admin(user_id, &cfg)
    };
    if !authorized {
        return Ok(());
    }

    if let Err(e) = ctx.openlist.login().await {
        error!("OpenList login failed: {}", e);
        bot.send_message(chat_id, format!("登录 OpenList 失败: {}", e))
            .await?;
        return Ok(());
    }

    let undone = match ctx.openlist.get_offline_download_undone_task().await {
        Ok(t) => t,
        Err(e) => {
            bot.send_message(chat_id, format!("获取未完成任务失败: {}", e))
                .await?;
            return Ok(());
        }
    };

    let done = match ctx.openlist.get_offline_download_done_task().await {
        Ok(t) => t,
        Err(e) => {
            bot.send_message(chat_id, format!("获取已完成任务失败: {}", e))
                .await?;
            return Ok(());
        }
    };

    // Combine all tasks
    let mut all_tasks = Vec::new();
    for mut task in undone {
        task.status = Some("undone".to_string());
        all_tasks.push(task);
    }
    let undone_count = all_tasks.len();

    for mut task in done {
        task.status = Some("done".to_string());
        all_tasks.push(task);
    }
    let done_count = all_tasks.len() - undone_count;

    let total = all_tasks.len();
    let total_pages = if total == 0 { 1 } else { total.div_ceil(10) };
    let page = page.clamp(1, total_pages);

    let start = (page - 1) * 10;
    let end = (start + 10).min(total);
    let page_tasks = &all_tasks[start..end];

    // Build text
    let mut text = "📥 离线下载状态\n".to_string();
    text.push_str("━━━━━━━━━━━━━━━━━━\n");
    text.push_str(&format!("⏳ 进行中: {} 个\n", undone_count));
    text.push_str(&format!("✅ 已完成: {} 个\n", done_count));
    text.push_str("━━━━━━━━━━━━━━━━━━\n");
    text.push_str(&format!(
        "共 {} 个任务 (第 {}/{} 页)\n\n",
        total, page, total_pages
    ));

    let mut buttons = Vec::new();
    for task in page_tasks {
        let (filename, _) = extract_file_info(&task.name);
        let task_status = task.status.as_deref().unwrap_or("unknown");
        let btn_text = if task_status == "undone" {
            format!("⏳ {} ({:.0}%)", filename, task.progress)
        } else {
            let size_str = format_size(task.total_bytes);
            format!("✅ {} ({})", filename, size_str)
        };

        let short_btn_text = if btn_text.chars().count() > 40 {
            btn_text.chars().take(37).collect::<String>() + "..."
        } else {
            btn_text
        };

        buttons.push(vec![InlineKeyboardButton::callback(
            short_btn_text,
            format!("ods_detail_{}", task.id),
        )]);
    }

    // Pagination
    let mut page_buttons = Vec::new();
    if page > 1 {
        page_buttons.push(InlineKeyboardButton::callback(
            "⬅️ 上一页",
            format!("ods_page_{}", page - 1),
        ));
    }
    if page < total_pages {
        page_buttons.push(InlineKeyboardButton::callback(
            "➡️ 下一页",
            format!("ods_page_{}", page + 1),
        ));
    }
    if !page_buttons.is_empty() {
        buttons.push(page_buttons);
    }
    buttons.push(vec![InlineKeyboardButton::callback("❌ 关闭", "ods_close")]);

    bot.send_message(chat_id, text)
        .reply_markup(InlineKeyboardMarkup::new(buttons))
        .await?;

    Ok(())
}

async fn archive_scope_idle(ctx: &BotContext, config: &crate::config::PostDownloadConfig) -> bool {
    if !config.organize_by_code {
        return true;
    }
    match ctx.openlist.get_offline_download_undone_task().await {
        Ok(tasks) => !tasks
            .iter()
            .any(|task| config.download_path(task).is_some()),
        Err(_) => {
            tracing::warn!("Could not check active downloads before number grouping");
            false
        }
    }
}

pub async fn start_background_notifier(bot: Option<Bot>, ctx: Arc<BotContext>) {
    info!("Starting background task monitor loop");
    let mut interval = tokio::time::interval(std::time::Duration::from_secs(30));
    let mut tracker = super::smartstrm::CompletionTracker::default();
    let webhook_client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("build SmartStrm webhook client");
    // A bounded retry queue coalesces each poll's completions into one scan.
    let mut attempts_left = 0;
    let mut pending_url = String::new();
    let mut pending_downloads = Vec::new();
    let mut active_refresh: Option<tokio::task::JoinHandle<()>> = None;
    loop {
        interval.tick().await;
        let (admin_id, webhook, post_download) = {
            let cfg = ctx.config.read().await;
            (
                cfg.user.admin,
                cfg.smartstrm.clone(),
                cfg.post_download.clone(),
            )
        };
        if pending_url != webhook.webhook_url || !webhook.enabled {
            attempts_left = 0;
            pending_url = webhook.webhook_url.clone();
        }
        match ctx.openlist.get_offline_download_done_task().await {
            Ok(done_tasks) => {
                let new_dones = tracker.observe(&done_tasks);
                if let Some(post_download) = post_download {
                    if webhook.enabled {
                        pending_downloads.extend(
                            new_dones
                                .iter()
                                .filter(|task| {
                                    task.succeeded() && post_download.download_path(task).is_some()
                                })
                                .map(|task| (*task).clone()),
                        );
                        if !pending_downloads.is_empty()
                            && active_refresh.as_ref().is_none_or(|job| job.is_finished())
                            && archive_scope_idle(&ctx, &post_download).await
                        {
                            let batch = std::mem::take(&mut pending_downloads);
                            let mut paths = BTreeSet::new();
                            let mut downloads = Vec::new();
                            for task in &batch {
                                if let Some(path) = post_download.download_path(task) {
                                    paths.insert(path.to_owned());
                                    downloads
                                        .push(super::organize_downloads::Download::new(task, path));
                                }
                            }
                            let openlist = ctx.openlist.clone();
                            let client = webhook_client.clone();
                            let smartstrm = webhook.clone();
                            active_refresh = Some(tokio::spawn(async move {
                                if let Err(error) = super::post_download::refresh(
                                    &openlist,
                                    &client,
                                    &smartstrm,
                                    &post_download,
                                    &paths,
                                    &downloads,
                                )
                                .await
                                {
                                    error!("Post-download refresh stopped: {error}");
                                }
                            }));
                        }
                    } else {
                        pending_downloads.clear();
                    }
                } else if webhook.enabled && new_dones.iter().any(|task| task.succeeded()) {
                    attempts_left = 3;
                }
                // Telegram delivery failure does not prevent the webhook.
                if attempts_left > 0 {
                    attempts_left -= 1;
                    match super::smartstrm::trigger(&webhook_client, &webhook).await {
                        Ok(()) => {
                            attempts_left = 0;
                            info!("SmartStrm webhook accepted download completion scan");
                        }
                        Err(error) => error!(
                            "SmartStrm webhook failed ({} retries remaining): {}",
                            attempts_left, error
                        ),
                    }
                }
                if let Some(bot) = &bot {
                    if admin_id == 0 {
                        continue;
                    }
                    for task in new_dones {
                        let (name, path) = extract_file_info(&task.name);
                        let msg = if let Some(error) =
                            task.error.as_deref().filter(|error| !error.is_empty())
                        {
                            format!(
                                "❌ 下载失败\n\n文件: {}\n路径: {}\n错误: {}",
                                name, path, error
                            )
                        } else {
                            format!(
                                "✅ 下载完成\n\n文件: {}\n大小: {}\n路径: {}",
                                name,
                                format_size(task.total_bytes),
                                path
                            )
                        };
                        if let Err(error) = bot.send_message(ChatId(admin_id), msg).await {
                            error!("Failed to send completion notification to admin: {}", error);
                        }
                    }
                }
            }
            Err(error) => error!("Monitor loop error fetching completed tasks: {}", error),
        }
    }
}
