// Local, in-memory UI preview. Never connects to OpenList, Telegram or cloud drives.
// Run: node scripts/preview-web.mjs
import { createServer } from "node:http";
import { readFile } from "node:fs/promises";
const port = Number(process.env.PREVIEW_PORT || 18180);
const base = new URL("../src/web/", import.meta.url);
const folders = new Map([
  [
    "/",
    [
      { name: "storage", is_dir: true, size: 0 },
      { name: "夸克", is_dir: true, size: 0 },
    ],
  ],
  [
    "/storage",
    [
      { name: "inbox", is_dir: true, size: 0 },
      { name: "library", is_dir: true, size: 0 },
      { name: "资料", is_dir: true, size: 0 },
    ],
  ],
  [
    "/storage/inbox",
    [
      { name: "收藏", is_dir: true, size: 0 },
      { name: "待整理", is_dir: true, size: 0 },
      ...Array.from({ length: 27 }, (_, i) => ({
        name: `示例视频 ${String(i + 1).padStart(2, "0")}.mkv`,
        is_dir: false,
        size: (i + 1) * 730000000,
      })),
    ],
  ],
  [
    "/storage/library",
    [
      { name: "星际穿越 (2014)", is_dir: true, size: 0 },
      { name: "流浪地球 (2019)", is_dir: true, size: 0 },
    ],
  ],
  ["/storage/documents", [{ name: "使用说明.pdf", is_dir: false, size: 1250000 }]],
  [
    "/夸克",
    [
      { name: "纪录片", is_dir: true, size: 0 },
      { name: "旅行记录", is_dir: true, size: 0 },
    ],
  ],
]);
let session = {
  smartstrm: { enabled: false, webhook_url: "" },
  username: "本地预览",
  secondary_required: false,
  download_path: "/",
  download_tool: "115 Open",
  media_types: [{ id: "example", label: "示例类型" }],
  allowed_sources: ["115", "quark", "magnet"],
  upload_limit: 16777216,
};
let signedIn = true;
let ticks = 0;
let added = [];
const done = Array.from({ length: 19 }, (_, i) => ({
  id: `done-${i}`,
  name: `${i === 2 ? "失败示例" : "已完成的示例资源"} ${i + 1}.mkv`,
  progress: 100,
  error: i === 2 ? "来源链接已失效，请检查链接后重新提交。" : "",
  status: i === 2 ? "失败" : "下载完成",
}));
function respond(res, code, data) {
  res.writeHead(code, {
    "Content-Type": "application/json; charset=utf-8",
    "Cache-Control": "no-store",
  });
  res.end(JSON.stringify(data));
}
const server = createServer(async (req, res) => {
  try {
    const url = new URL(req.url, "http://127.0.0.1");
    if (req.method === "GET") {
      const name = {
        "/": "index.html",
        "/app.css": "app.css",
        "/app.js": "app.js",
      }[url.pathname];
      if (!name) {
        respond(res, 404, { error: "Not found" });
        return;
      }
      let content = await readFile(new URL(name, base), "utf8");
      if (name === "index.html")
        content = content.replace(
          'id="preview-note" class="preview-note" hidden',
          'id="preview-note" class="preview-note"',
        );
      res.writeHead(200, {
        "Content-Type": name.endsWith("css")
          ? "text/css"
          : name.endsWith("js")
            ? "text/javascript"
            : "text/html; charset=utf-8",
        "Cache-Control": "no-store",
      });
      res.end(content);
      return;
    }
    let raw = "";
    for await (const chunk of req) {
      raw += chunk;
      if (raw.length > 17000000) {
        respond(res, 413, { error: "文件过大" });
        return;
      }
    }
    if (url.pathname === "/api/login") {
      signedIn = true;
      respond(res, 200, { ok: true });
      return;
    }
    if (url.pathname === "/api/logout") {
      signedIn = false;
      respond(res, 200, { ok: true });
      return;
    }
    if (!signedIn) {
      respond(res, 401, { error: "请登录" });
      return;
    }
    if (url.pathname === "/api/session") {
      respond(res, 200, session);
      return;
    }
    if (url.pathname === "/api/upload") {
      const path = url.searchParams.get("path");
      const name = url.searchParams.get("name");
      const list = folders.get(path) || [];
      if (list.some((x) => x.name === name)) {
        respond(res, 400, { error: "同名文件已存在" });
        return;
      }
      list.push({ name, is_dir: false, size: Buffer.byteLength(raw) });
      folders.set(path, list);
      respond(res, 200, {
        kind: "message",
        text: "预览文件已添加，仅保存在内存中。",
      });
      return;
    }
    const body = JSON.parse(raw || "{}");
    let data;
    if (url.pathname !== "/api/action") {
      respond(res, 404, { error: "Not found" });
      return;
    }
    switch (body.action) {
      case "storages":
        data = {
          kind: "storages",
          items: [
            { mount_path: "/115", remark: "115 云盘 · 示例存储" },
            { mount_path: "/夸克", remark: "夸克网盘 · 示例存储" },
            { mount_path: "/资料归档", remark: "个人文档 · 示例存储" },
          ],
        };
        break;
      case "browse":
        data = {
          kind: "files",
          path: body.path,
          items: folders.get(body.path) || [],
        };
        break;
      case "file":
        data = {
          kind: "file",
          name: body.path.split("/").at(-1),
          size: 1825000000,
          url: "",
        };
        break;
      case "search":
        data = {
          kind: "search",
          warnings: [],
          items: Array.from({ length: 22 }, (_, i) => ({
            name: `${body.keyword} · ${["1080P 高清合集", "4K 修复版", "完整收藏版"][i % 3]} ${i + 1}`,
            pan_type: ["115", "quark", "magnet"][i % 3],
            size: `${3 + i}.2 GB`,
            url: `https://example.com/preview/resource-${i}`,
            password: i % 3 === 1 ? "1234" : "",
          })),
        };
        break;
      case "tasks":
        ticks++;
        data = {
          kind: "tasks",
          undone: [
            ...added,
            {
              id: "active-1",
              name: "纪录片合集 · 第一季.mkv",
              progress: Math.min(96, 42 + ticks),
              status: "正在下载 · 115 Cloud",
            },
            {
              id: "active-2",
              name: "旅行记录 2026.mp4",
              progress: 12,
              status: "等待下载",
            },
          ],
          done,
        };
        break;
      case "tools":
        data = { kind: "tools", items: ["115 Cloud", "aria2"] };
        break;
      case "remove":
        folders.set(
          body.path,
          (folders.get(body.path) || []).filter((x) => x.name !== body.name),
        );
        for (const path of folders.keys())
          if (
            path === `${body.path}/${body.name}` ||
            path.startsWith(`${body.path}/${body.name}/`)
          )
            folders.delete(path);
        data = { kind: "message", text: "示例项目已删除。" };
        break;
      case "mkdir": {
        const list = folders.get(body.path) || [];
        if (list.some((x) => x.name === body.name)) {
          respond(res, 400, { error: "同名项目已存在" });
          return;
        }
        list.push({ name: body.name, is_dir: true, size: 0 });
        folders.set(body.path, list);
        folders.set(`${body.path}/${body.name}`, []);
        data = { kind: "message", text: "示例文件夹已创建。" };
        break;
      }
      case "download":
        added.push({
          id: `new-${added.length}`,
          name: `新提交的下载 ${added.length + 1}`,
          progress: 0,
          status: "等待下载",
        });
        data = { kind: "message", text: "示例下载已提交。" };
        break;
      case "settings":
        session = {
          ...session,
          download_path: body.path,
          download_tool: body.tool,
          allowed_sources: body.allowed_sources,
          smartstrm: body.smartstrm || session.smartstrm,
        };
        data = { kind: "message", text: "预览设置已更新（仅内存）。" };
        break;
      case "refresh":
        data = { kind: "message", text: "示例缓存已刷新。" };
        break;
      default:
        respond(res, 400, { error: "预览暂不支持此操作" });
        return;
    }
    await new Promise((resolve) => setTimeout(resolve, 160));
    respond(res, 200, data);
  } catch {
    respond(res, 500, { error: "预览请求异常" });
  }
});
server.listen(port, "127.0.0.1", () =>
  console.log(`OpenList Bot 本地预览：http://127.0.0.1:${port}（示例数据）`),
);
