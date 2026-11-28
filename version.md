# 版本记录

## v0.3.3

- 兼容 Emby 返回未设置 Key 的其他计划任务，避免影响扫描完成检测。

## v0.3.2

- 下载归档并完成 Emby 扫描后，按本批番号补合并仍分开的海报。合并后检查用户视图和播放版本数量。
- 增加可选的 Emby 媒体库路径和按番号补处理命令。

## v0.3.1

- 验证视频已归档后，清理本批移动后确认已经为空的源目录，避免 SmartStrm 按云盘目录树重新生成旧目录。

## v0.3.0

- 支持下载成功后在 OpenList 按番号归档云盘源视频，再执行 SmartStrm 和 Emby 扫描。
- 同名版本使用不同文件名，移后检查源和目标目录。分段和带配套字幕或 NFO 的作品保留以供人工整理。
- 新增按号码预览及可选执行的 `organize-downloads NUMBER [--apply]` 命令。

## v0.2.0

- 在 OpenList 离线下载成功后依次刷新目标目录、运行 SmartStrm 任务并提交 Emby 媒体库扫描。
- 等待 SmartStrm 任务日志确认生成成功后再调用 Emby，合并同批次的重复目录刷新。
- 新增只读日志和密钥挂载示例，以及 `test-post-download-refresh` 联动验证命令。
- 未配置 `post_download` 时沿用 SmartStrm webhook 联动。
