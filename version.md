# 版本记录

## v0.2.0

- 在 OpenList 离线下载成功后依次刷新目标目录、运行 SmartStrm 任务并提交 Emby 媒体库扫描。
- 等待 SmartStrm 任务日志确认生成成功后再调用 Emby，合并同批次的重复目录刷新。
- 新增只读日志和密钥挂载示例，以及 `test-post-download-refresh` 联动验证命令。
- 未配置 `post_download` 时沿用 SmartStrm webhook 联动。
