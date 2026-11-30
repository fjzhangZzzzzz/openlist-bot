"use strict";
const $ = (id) => document.getElementById(id);
let account = null;
let pending = 0;
let taskPanel = null;
let taskTimer = null;
let dialogAction = null;
let dialogPending = false;
let viewEpoch = 0;
let authEpoch = 0;
let dialogEpoch = 0;

function el(tag, text, cls) {
  const node = document.createElement(tag);
  if (text !== undefined && text !== null) node.textContent = String(text);
  if (cls) node.className = cls;
  return node;
}
function button(text, callback, cls = "chip") {
  const node = el("button", text, cls);
  node.type = "button";
  node.addEventListener("click", () =>
    Promise.resolve().then(callback).catch(showError),
  );
  return node;
}
function size(bytes) {
  if (!Number.isFinite(Number(bytes))) return "—";
  const value = Math.max(0, Number(bytes));
  if (value < 1024) return `${value} B`;
  const unit = Math.min(4, Math.floor(Math.log(value) / Math.log(1024)));
  return `${(value / 1024 ** unit).toFixed(1)} ${["B", "KB", "MB", "GB", "TB"][unit]}`;
}
function scrollChat() {
  $("chat").scrollTop = $("chat").scrollHeight;
}
function message(text, user = false) {
  $("welcome").hidden = true;
  const wrapper = el("article", null, `message ${user ? "user" : "bot"}`);
  const content = el("div", null, user ? "bubble" : "bot-content");
  if (!user) wrapper.append(el("div", "OPENLIST / 工作台", "bot-label"));
  if (text)
    content.append(user ? document.createTextNode(text) : el("p", text));
  wrapper.append(content);
  $("chat").append(wrapper);
  scrollChat();
  return content;
}
function showError(error) {
  notice(error.message || "操作失败，请稍后重试。", true);
}
function loggedOut() {
  authEpoch++;
  dialogEpoch++;
  account = null;
  taskPanel = null;
  lastFiles = lastSearch = lastTasks = null;
  searchKeyword = "";
  searchType = "";
  currentPath = "";
  fileFilter = "";
  selectedFiles.clear();
  pages.clear();
  $("view-content").replaceChildren();
  clearInterval(taskTimer);
  taskTimer = null;
  if ($("operation-dialog").open) $("operation-dialog").close();
  $("workspace").hidden = true;
  $("login-screen").hidden = false;
  clearChat();
}
async function api(path, body = {}, options = {}) {
  const epoch = authEpoch;
  const headers = { "X-Openlist-Web": "1", ...options.headers };
  if (!options.binary) headers["Content-Type"] = "application/json";
  const response = await fetch(path, {
    method: "POST",
    credentials: "same-origin",
    headers,
    body: options.binary ? body : JSON.stringify(body),
  });
  let data;
  try {
    data = await response.json();
  } catch {
    data = {
      error:
        response.status === 413
          ? "请求过大，单个上传文件不能超过 16 MB。"
          : "服务响应异常，请检查连接。",
    };
  }
  if (!response.ok) {
    if (response.status === 401 && path !== "/api/login" && epoch === authEpoch)
      loggedOut();
    throw new Error(data.error || "操作失败");
  }
  return data;
}
async function busy(work) {
  pending++;
  $("busy").hidden = false;
  try {
    return await work();
  } finally {
    pending--;
    $("busy").hidden = pending === 0;
  }
}
async function rawAction(action, extra = {}) {
  return api("/api/action", { action, ...extra });
}
async function perform(action, extra = {}, label) {
  const epoch = viewEpoch;
  const reading = ["browse", "storages", "search", "tasks", "file"].includes(
    action,
  );
  const request = reading ? ++readEpoch : readEpoch;
  if (label && activeView === "commands") message(label, true);
  return busy(async () => {
    const data = await rawAction(action, extra);
    if (account && epoch === viewEpoch && (!reading || request === readEpoch))
      render(
        data.kind === "search" ? { ...data, keyword: extra.keyword } : data,
      );
    return data;
  });
}
async function loadSession() {
  const epoch = authEpoch;
  const session = await api("/api/session");
  if (epoch !== authEpoch) return false;
  account = session;
  $("login-screen").hidden = true;
  $("workspace").hidden = false;
  $("account").textContent = account.username;
  $("security-label").textContent = account.auth_method === "pocket-id"
    ? "Pocket ID 身份已验证"
    : account.secondary_required
      ? "二级密码保护已启用"
      : "登录密码保护已启用";
  return true;
}
function safeLink(url, text) {
  try {
    const parsed = new URL(url);
    if (!["https:", "http:", "magnet:", "ed2k:"].includes(parsed.protocol))
      return null;
    const node = el("a", text, "file-link");
    node.href = parsed.href;
    node.target = "_blank";
    node.rel = "noopener noreferrer";
    return node;
  } catch {
    return null;
  }
}
function paged(
  container,
  items,
  renderRow,
  emptyText = "这里暂时没有内容。",
  key = "default",
) {
  let page = pages.get(key) || 0;
  function draw() {
    page = Math.max(0, Math.min(page, Math.ceil(items.length / 12) - 1));
    pages.set(key, page);
    container.replaceChildren();
    if (!items.length) {
      container.append(el("div", emptyText, "empty"));
      return;
    }
    items
      .slice(page * 12, (page + 1) * 12)
      .forEach((item) => container.append(renderRow(item)));
    if (items.length > 12) {
      const pager = el("div", null, "pager");
      const previous = button("← 上一页", () => {
        page--;
        draw();
      });
      previous.disabled = page === 0;
      const next = button("下一页 →", () => {
        page++;
        draw();
      });
      next.disabled = (page + 1) * 12 >= items.length;
      pager.append(
        previous,
        el(
          "span",
          `${page + 1} / ${Math.ceil(items.length / 12)} · ${items.length} 项`,
        ),
        next,
      );
      container.append(pager);
    }
  }
  draw();
}
function childPath(path, name) {
  return `${path.replace(/\/$/, "")}/${name}`;
}
function parentPath(path) {
  return path.replace(/\/+$/, "").split("/").slice(0, -1).join("/") || "/";
}

const viewTitles = {
  files: "文件浏览",
  search: "资源搜索",
  tasks: "下载任务",
  commands: "快捷命令",
};
let activeView = "search";
let currentPath = "";
let lastFiles = null;
let lastSearch = null;
let lastTasks = null;
let searchKeyword = "";
let searchType = "";
let fileFilter = "";
let fileSort = "name";
let taskFilter = "all";
let readEpoch = 0;
const pages = new Map();
const selectedFiles = new Set();

function notice(text, error = false) {
  const node = $("notice");
  node.textContent = text;
  node.hidden = !text;
  node.classList.toggle("is-error", error);
}
function viewLink(text, view, path) {
  const link = el("a", text);
  link.href = `#${view}${path === undefined ? "" : `?path=${encodeURIComponent(path)}`}`;
  return link;
}
function setView(view) {
  activeView = view;
  dialogEpoch++;
  if ($("operation-dialog").open && !dialogPending)
    $("operation-dialog").close();
  viewEpoch++;
  readEpoch++;
  taskPanel = null;
  clearInterval(taskTimer);
  taskTimer = null;
  $("view-title").textContent = viewTitles[view];
  $("chat").hidden = view !== "commands";
  document.querySelector(".composer-area").hidden = view !== "commands";
  $("view-content").hidden = view === "commands";
  $("view-content").replaceChildren();
  document.querySelectorAll("[data-view]").forEach((node) => {
    if (node.dataset.view === view) node.setAttribute("aria-current", "page");
    else node.removeAttribute("aria-current");
  });
  notice("");
}
function route(view, path) {
  const hash = `#${view}${path === undefined ? "" : `?path=${encodeURIComponent(path)}`}`;
  if (globalThis.location?.hash === hash) return navigate(view, path);
  if (globalThis.location) globalThis.location.hash = hash;
  else return navigate(view, path);
}
async function navigate(view = "search", path) {
  if (!account) return;
  if (!viewTitles[view]) view = "search";
  setView(view);
  if (view === "files") {
    if (path !== undefined && path !== currentPath) {
      fileFilter = "";
      selectedFiles.clear();
    }
    currentPath = path ?? currentPath;
    await perform(
      currentPath ? "browse" : "storages",
      currentPath ? { path: currentPath } : {},
    );
  } else if (view === "search") {
    drawSearch(lastSearch);
  } else if (view === "tasks") {
    await perform("tasks");
  }
}
function readRoute() {
  const [view, query = ""] = (location.hash.slice(1) || "search").split("?");
  return navigate(
    view,
    new URLSearchParams(query).get("path") ?? undefined,
  ).catch(showError);
}
function tablePanel(title, caption) {
  const root = el("section", null, "workspace-panel");
  const heading = el("div", null, "section-heading");
  const text = el("div");
  text.append(el("h2", title), el("p", caption, "muted"));
  heading.append(text);
  const body = el("div", null, "list-body");
  root.append(heading, body);
  $("view-content").append(root);
  return { root, heading, body };
}
function createSelect(label, values, value, change) {
  const select = el("select", null, "toolbar-select");
  select.setAttribute("aria-label", label);
  for (const [id, text] of values) select.append(new Option(text, id));
  select.value = value;
  select.addEventListener("change", () => change(select.value));
  return select;
}
function breadcrumbs(path) {
  const nav = el("nav", null, "breadcrumbs");
  nav.setAttribute("aria-label", "当前目录");
  nav.append(viewLink("全部存储", "files", ""));
  let full = "";
  const parts = path.split("/").filter(Boolean);
  if (!parts.length) nav.append(el("span", "/", "muted"));
  parts.forEach((part, i) => {
    full += `/${part}`;
    nav.append(el("span", "/", "muted"));
    const link = viewLink(part, "files", full);
    if (i === parts.length - 1) link.setAttribute("aria-current", "location");
    nav.append(link);
  });
  return nav;
}
function refreshFiles() {
  return perform(
    currentPath ? "browse" : "storages",
    currentPath ? { path: currentPath } : {},
  );
}
function deleteFiles(path, names) {
  const remaining = [...names];
  openOperation(
    names.length > 1 ? `删除 ${names.length} 个项目` : "删除文件",
    `位置：${path}\n${names.join("\n")}\n将删除网盘中的原文件；文件夹内的内容也会删除。工作台无法撤销。`,
    [],
    true,
    async (_, password) => {
      const owner = viewEpoch;
      let count = 0;
      let failure;
      try {
        for (const name of [...remaining]) {
          await rawAction("remove", {
            path,
            name,
            secondary_password: password,
          });
          selectedFiles.delete(name);
          remaining.shift();
          count++;
        }
      } catch (error) {
        failure = error;
      }
      if (owner === viewEpoch && activeView === "files")
        await refreshFiles().catch(showError);
      if (failure) {
        $("dialog-description").textContent =
          `剩余 ${remaining.length} 项：\n${remaining.join("\n")}\n重试只会处理这些项目。`;
        throw new Error(
          `本次已删除 ${count} 项，其余未完成：${failure.message}`,
        );
      }
      notice(`已删除 ${count} 个项目。`);
    },
  );
}
function render(data) {
  if (data.kind === "message") {
    notice(data.text);
    return;
  }
  if (data.kind === "file") {
    openOperation(
      data.name,
      `文件大小：${size(data.size)}`,
      [],
      false,
      async () => {},
    );
    const link = data.url && safeLink(data.url, "打开 / 下载文件 ↗");
    $("dialog-fields").append(link || el("p", "此存储未提供可用直链。"));
    $("dialog-submit").textContent = "关闭";
    return;
  }
  $("view-content").replaceChildren();
  if (data.kind === "storages") {
    currentPath = "";
    const view = tablePanel("我的存储", "选择一个存储空间，开始浏览文件。");
    view.body.classList.add("storage-grid");
    for (const item of data.items) {
      const card = viewLink("", "files", item.mount_path || "/");
      card.className = "storage-card";
      card.append(
        el("span", "▤", "storage-symbol"),
        el("strong", item.mount_path || "/"),
        el("small", item.disabled ? "已停用" : item.remark || "浏览文件 →"),
      );
      if (item.disabled) {
        card.removeAttribute("href");
        card.setAttribute("aria-disabled", "true");
      }
      view.body.append(card);
    }
    if (!data.items.length)
      view.body.append(
        el("p", "暂无可用存储，请先在 OpenList 中添加存储。", "empty"),
      );
    view.heading.append(viewLink("浏览根目录", "files", "/"));
  } else if (data.kind === "files") {
    if (data.path !== currentPath) {
      fileFilter = "";
      selectedFiles.clear();
    }
    currentPath = data.path;
    lastFiles = data;
    const valid = new Set(data.items.map((item) => item.name));
    for (const name of selectedFiles)
      if (!valid.has(name)) selectedFiles.delete(name);
    drawFiles(data);
  } else if (data.kind === "search") {
    lastSearch = data;
    drawSearch(data);
  } else if (data.kind === "tasks") {
    lastTasks = data;
    drawTasks(data);
    if (!taskTimer) taskTimer = setInterval(() => pollTasks(false), 30000);
  }
}
function drawFiles(data) {
  $("view-content").replaceChildren();
  $("view-content").append(breadcrumbs(data.path));
  const folderCount = data.items.filter((item) => item.is_dir).length;
  const view = tablePanel(
    data.path.split("/").filter(Boolean).at(-1) || "根目录",
    `${folderCount} 个文件夹 · ${data.items.length - folderCount} 个文件`,
  );
  const tools = el("div", null, "toolbar-actions");
  tools.append(
    button("＋ 新建文件夹", () =>
      openOperation(
        "新建文件夹",
        `位置：${data.path}`,
        [{ name: "name", label: "文件夹名称", required: true }],
        true,
        async (values, password) => {
          await rawAction("mkdir", {
            path: data.path,
            name: values.name,
            secondary_password: password,
          });
          if (activeView === "files" && currentPath === data.path)
            await refreshFiles().catch(showError);
          notice("文件夹已创建。");
        },
      ),
    ),
    button("上传文件", () => uploadDialog(data.path)),
    button("刷新", refreshFiles),
  );
  view.heading.append(tools);
  const toolbar = el("div", null, "list-toolbar");
  const filter = el("input", null, "file-filter");
  filter.type = "search";
  filter.placeholder = "筛选当前目录中的文件…";
  filter.setAttribute("aria-label", "筛选当前目录");
  filter.value = fileFilter;
  toolbar.append(
    filter,
    createSelect(
      "排序",
      [
        ["name", "名称 A → Z"],
        ["size", "文件大小 ↓"],
      ],
      fileSort,
      (value) => {
        fileSort = value;
        pages.delete(`files:${data.path}`);
        drawRows();
      },
    ),
  );
  const selection = el("div", null, "selection-bar");
  const rows = el("div");
  view.body.append(toolbar, selection, rows);
  function drawRows() {
    const items = data.items
      .filter((item) =>
        item.name.toLocaleLowerCase().includes(fileFilter.toLocaleLowerCase()),
      )
      .sort(
        (a, b) =>
          Number(b.is_dir) - Number(a.is_dir) ||
          (fileSort === "size" ? b.size - a.size : 0) ||
          a.name.localeCompare(b.name, "zh-CN"),
      );
    selection.replaceChildren();
    const label = el("label", null, "select-all");
    const all = el("input");
    all.type = "checkbox";
    all.checked =
      items.length > 0 && items.every((item) => selectedFiles.has(item.name));
    all.indeterminate =
      !all.checked && items.some((item) => selectedFiles.has(item.name));
    all.disabled = !items.length;
    all.addEventListener("change", () => {
      for (const item of items)
        all.checked
          ? selectedFiles.add(item.name)
          : selectedFiles.delete(item.name);
      drawRows();
    });
    label.append(all, document.createTextNode("选择筛选结果"));
    selection.append(
      label,
      el(
        "span",
        selectedFiles.size
          ? `已选 ${selectedFiles.size} 项`
          : `${items.length} 项`,
        "muted",
      ),
    );
    if (selectedFiles.size)
      selection.append(
        button(
          "删除所选",
          () => deleteFiles(data.path, [...selectedFiles]),
          "chip danger",
        ),
        button("取消选择", () => {
          selectedFiles.clear();
          drawRows();
        }),
      );
    paged(
      rows,
      items,
      (item) => {
        const row = el("div", null, "file-row");
        const check = el("input", null, "row-check");
        check.type = "checkbox";
        check.checked = selectedFiles.has(item.name);
        check.setAttribute("aria-label", `选择 ${item.name}`);
        check.addEventListener("change", () => {
          check.checked
            ? selectedFiles.add(item.name)
            : selectedFiles.delete(item.name);
          drawRows();
        });
        const path = childPath(data.path, item.name);
        const main = item.is_dir
          ? viewLink(item.name, "files", path)
          : button(
              item.name,
              () => perform("file", { path }),
              "file-open row-main",
            );
        main.className = "file-open row-main";
        main.append(el("small", item.is_dir ? "文件夹" : "文件"));
        const more = el("details", null, "row-menu");
        const summary = el("summary", "•••");
        summary.setAttribute("aria-label", `${item.name} 的更多操作`);
        more.append(
          summary,
          button(
            "删除",
            () => deleteFiles(data.path, [item.name]),
            "chip danger",
          ),
        );
        row.append(
          check,
          el("span", item.is_dir ? "▱" : "▧", "row-icon"),
          main,
          el("span", item.is_dir ? "—" : size(item.size), "file-size"),
          more,
        );
        return row;
      },
      fileFilter
        ? "没有匹配的文件，请换个关键词。"
        : "这个目录还是空的，可以上传文件或新建文件夹。",
      `files:${data.path}`,
    );
  }
  filter.addEventListener("input", () => {
    fileFilter = filter.value;
    pages.delete(`files:${data.path}`);
    drawRows();
  });
  drawRows();
}
function drawSearch(data) {
  $("view-content").replaceChildren();
  const view = tablePanel(
    "寻找下一份资源",
    "搜索已配置的网盘与资源来源，找到后可直接提交下载。",
  );
  const form = el("form", null, "search-form");
  const input = el("input");
  input.type = "search";
  input.required = true;
  input.maxLength = 512;
  input.placeholder = "输入资源名称或关键词…";
  input.setAttribute("aria-label", "资源关键词");
  input.value = searchKeyword;
  input.addEventListener("input", () => {
    searchKeyword = input.value;
  });
  const submit = el("button", "搜索资源", "primary compact");
  submit.type = "submit";
  form.append(input, submit);
  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    searchKeyword = input.value.trim();
    if (!searchKeyword) return;
    searchType = "";
    pages.delete("search");
    submit.disabled = true;
    try {
      await perform("search", { keyword: searchKeyword });
    } catch (error) {
      showError(error);
    } finally {
      submit.disabled = false;
    }
  });
  view.body.append(form);
  if (!data) {
    view.body.append(
      el(
        "div",
        "输入关键词开始搜索，结果会保留在这里，切换页面也不丢失。",
        "empty search-empty",
      ),
    );
    return;
  }
  if (data.warnings?.length)
    view.body.append(el("p", data.warnings.join("；"), "inline-warning"));
  const controls = el("div", null, "search-controls");
  const resultRows = el("div");
  const count = el("span", "", "muted");
  controls.append(
    count,
    createSelect(
      "筛选网盘类型",
      [
        ["", "全部类型"],
        ...[...new Set(data.items.map((x) => x.pan_type))]
          .sort()
          .map((x) => [x, x]),
      ],
      searchType,
      (value) => {
        searchType = value;
        pages.delete("search");
        draw();
      },
    ),
  );
  view.body.append(controls, resultRows);
  function draw() {
    const items = data.items.filter(
      (item) => !searchType || item.pan_type === searchType,
    );
    count.textContent = `“${data.keyword || searchKeyword}” · ${items.length} 个结果`;
    paged(
      resultRows,
      items,
      (item) => {
        const row = el("div", null, "search-row");
        const main = el("div", null, "row-main");
        main.append(
          el("strong", item.name || "未命名资源"),
          el(
            "small",
            [
              item.pan_type,
              item.size,
              item.password ? `提取码：${item.password}` : "",
            ]
              .filter(Boolean)
              .join(" · "),
          ),
        );
        const link = safeLink(item.url, "查看来源 ↗");
        if (link) main.append(link);
        const submit = button(
          item.pan_type === "magnet" ? "提交磁力" : "分享链接请在 115 官方转存",
          () =>
            item.pan_type === "magnet" &&
            downloadDialog(item.url, {
              keyword: data.keyword || searchKeyword,
              resource_title: item.name || "",
            }),
        );
        submit.disabled = item.pan_type !== "magnet";
        row.append(
          el("span", "↗", "row-icon"),
          main,
          submit,
        );
        return row;
      },
      "没有匹配的资源，请尝试其他关键词或搜索源。",
      "search",
    );
  }
  draw();
}
function drawTasks(data) {
  $("view-content").replaceChildren();
  const view = tablePanel("下载队列", "每 30 秒自动更新 · 页面切换后暂停更新");
  view.body.append(
    el(
      "p",
      "OpenList 任务状态与目录内容分开显示。遇到失败、10008 或状态未知时，可刷新目标目录查看文件证据；目录中已有文件不一定由该任务产生，也不代表内容完整。请核对后再决定是否重试。",
      "inline-warning",
    ),
  );
  const tools = el("div", null, "toolbar-actions");
  tools.append(
    button("立即更新", () => pollTasks(true)),
    button("＋ 新建下载", () => downloadDialog(), "primary compact"),
  );
  view.heading.append(tools);
  const tabs = el("div", null, "task-tabs");
  const counts = {
    all: data.undone.length + data.done.length,
    running: data.undone.length,
    done: data.done.filter((x) => x.result_state === "succeeded").length,
    failed: data.done.filter((x) => x.result_state !== "succeeded").length,
  };
  for (const [key, label] of [
    ["all", "全部"],
    ["running", "进行中"],
    ["done", "已完成"],
    ["failed", "需核对"],
  ]) {
    const tab = button(
      `${label} ${counts[key]}`,
      () => {
        taskFilter = key;
        pages.delete("tasks");
        drawTasks(lastTasks);
      },
      "task-tab",
    );
    tab.setAttribute("aria-pressed", String(taskFilter === key));
    tabs.append(tab);
  }
  taskPanel = el("div");
  view.body.append(tabs, taskPanel);
  renderTasks(data, taskPanel);
}
function renderTasks(data, target) {
  const items = [
    ...data.undone.map((t) => ({ ...t, finished: false })),
    ...data.done.map((t) => ({ ...t, finished: true })),
  ].filter(
    (t) =>
      taskFilter === "all" ||
      (taskFilter === "running"
        ? !t.finished
        : taskFilter === "failed"
          ? t.finished && t.result_state !== "succeeded"
          : t.finished && t.result_state === "succeeded"),
  );
  paged(
    target,
    items,
    (task) => {
      const row = el("div", null, "task-row");
      const main = el("div", null, "row-main");
      const title = [task.media_type_label, task.keyword, task.resource_title]
        .filter((value) => typeof value === "string" && value.trim())
        .join(" · ");
      const statusText = task.error || task.status ||
        (task.result_state === "succeeded"
          ? "OpenList 已完成"
          : task.result_state === "failed"
            ? "OpenList 报告失败"
            : task.finished
              ? "OpenList 状态未确认"
              : "正在下载");
      main.append(
        el("strong", title || task.name || "未命名任务"),
        el("small", statusText),
      );
      if (task.target_path)
        main.append(
          el(
            "small",
            [
              task.destination === "inbox"
                ? "暂存"
                : task.destination === "videos"
                  ? "直接入库"
                  : task.destination,
              task.target_path,
            ]
              .filter(Boolean)
              .join(" · "),
          ),
        );
      if (task.verification) {
        const verification = task.verification;
        main.append(
          el(
            "small",
            `目录核对时间：${new Date(verification.checked_at * 1000).toLocaleString()}`,
          ),
        );
        if (verification.error) {
          main.append(el("small", verification.error, "inline-warning"));
        } else if (!verification.items.length) {
          main.append(
            el("small", "目录中未发现可显示内容；这不能单独判定任务失败。"),
          );
        } else {
          main.append(
            el(
              "small",
              verification.complete
                ? "目标目录内容（不保证均由本任务产生）："
                : "目标目录部分内容（列表已截断，不能确认完整）：",
            ),
          );
          for (const item of verification.items.slice(0, 5))
            main.append(
              el(
                "small",
                `${item.is_dir ? "文件夹" : size(item.size)} · ${item.path}`,
              ),
            );
          if (verification.items.length > 5)
            main.append(
              el("small", `另有 ${verification.items.length - 5} 项未展示。`),
            );
        }
      }
      const progress = el("progress");
      progress.max = 100;
      progress.value = Math.min(100, Math.max(0, Number(task.progress) || 0));
      progress.setAttribute("aria-label", `${title || task.name} 下载进度`);
      if (!task.finished) main.append(progress);
      if (
        task.finished &&
        task.target_path &&
        task.task_account
      ) {
        main.append(
          button("刷新并查看目标目录", async () => {
            const result = await busy(() =>
              rawAction("verify_task", {
                task_id: task.id,
                task_account: task.task_account,
              }),
            );
            for (const bucket of [lastTasks.undone, lastTasks.done]) {
              const tracked = bucket.find(
                (item) =>
                  item.id === task.id &&
                  item.task_account === task.task_account,
              );
              if (tracked) tracked.verification = result.verification;
            }
            drawTasks(lastTasks);
            notice(
              result.saved
                ? "目录核对结果已保存。"
                : "目录结果已显示，但任务记录未能持久化；服务重启后可能丢失。",
            );
          }, "compact"),
        );
      }
      const failed = task.result_state === "failed";
      row.append(
        el(
          "span",
          failed ? "!" : task.result_state === "unknown" ? "?" : task.finished ? "✓" : "↓",
          `task-symbol ${failed ? "failed" : ""}`,
        ),
        main,
        el(
          "span",
          task.finished
            ? task.result_state === "succeeded"
              ? "已完成"
              : task.result_state === "failed"
                ? "失败"
                : "需核对"
            : `${progress.value.toFixed(0)}%`,
          "task-status",
        ),
      );
      return row;
    },
    "这里暂无本工作台提交的任务。",
    "tasks",
  );
}
let polling = false;
async function pollTasks(manual) {
  if (
    polling ||
    !account ||
    activeView !== "tasks" ||
    (!manual && document.hidden)
  )
    return;
  polling = true;
  const owner = viewEpoch;
  const request = ++readEpoch;
  try {
    const data = await rawAction("tasks");
    if (
      owner === viewEpoch &&
      request === readEpoch &&
      activeView === "tasks"
    ) {
      lastTasks = data;
      drawTasks(data);
      if (manual) notice("任务状态已更新。");
    }
  } catch (error) {
    if (manual && owner === viewEpoch) showError(error);
  } finally {
    polling = false;
  }
}

function openOperation(title, description, fields, sensitive, action) {
  if (dialogPending || !account) return;
  dialogEpoch++;
  $("dialog-title").textContent = title;
  $("dialog-submit").textContent = title.startsWith("删除")
    ? "确认删除"
    : "确认";
  $("dialog-description").textContent = description;
  $("dialog-fields").replaceChildren();
  $("dialog-error").textContent = "";
  $("secondary-password").value = "";
  $("secondary-field").hidden = !(sensitive && account.secondary_required);
  $("secondary-password").required = sensitive && account.secondary_required;
  for (const field of fields) {
    const label = el("label", field.label);
    const node = el(
      field.options
        ? "select"
        : field.type === "textarea"
          ? "textarea"
          : "input",
    );
    node.name = field.name;
    node.required = Boolean(field.required);
    if (field.options)
      field.options.forEach((v, index) => node.append(new Option(field.labels?.[index] || v, v)));
    else if (field.type !== "textarea") node.type = field.type || "text";
    if (node.type !== "file") node.value = field.value || "";
    label.append(node);
    if (field.note) label.append(el("small", field.note));
    $("dialog-fields").append(label);
  }
  dialogAction = action;
  $("dialog-submit").disabled = false;
  $("close-dialog").disabled = false;
  $("operation-dialog").showModal();
}
$("operation-form").addEventListener("submit", async (event) => {
  event.preventDefault();
  if (dialogPending) return;
  dialogPending = true;
  $("dialog-submit").disabled = true;
  $("close-dialog").disabled = true;
  $("dialog-error").textContent = "";
  const password = $("secondary-password").value;
  $("secondary-password").value = "";
  try {
    const values = Object.fromEntries(new FormData(event.currentTarget));
    await dialogAction(values, password || undefined);
    $("operation-dialog").close();
  } catch (e) {
    $("dialog-error").textContent = e.message;
  } finally {
    dialogPending = false;
    $("dialog-submit").disabled = false;
    $("close-dialog").disabled = false;
  }
});
$("close-dialog").addEventListener("click", () => {
  if (!dialogPending) $("operation-dialog").close();
});
$("operation-dialog").addEventListener("cancel", (e) => {
  if (dialogPending) e.preventDefault();
});
$("operation-dialog").addEventListener("close", () => {
  dialogEpoch++;
  $("secondary-password").value = "";
  $("dialog-fields").replaceChildren();
  dialogAction = null;
});

async function downloadDialog(urls = "", metadata = {}) {
  if (dialogPending || !account) return;
  const epoch = ++dialogEpoch;
  const sessionEpoch = authEpoch;
  const data = await busy(() => rawAction("tools"));
  if (epoch !== dialogEpoch || sessionEpoch !== authEpoch || !account) return;
  const tools = data.items.filter((tool) => tool === "115 Open");
  if (!tools.length)
    throw new Error("OpenList 没有可用的离线下载工具，请先配置下载工具。");
  openOperation(
    "新建离线下载",
    "选择暂存或直接入库，再选择媒体类型。提交成功不代表文件已落盘。",
    [
      {
        name: "urls",
        label: "下载链接",
        type: "textarea",
        value: urls,
        required: true,
        note: "只提交磁力链接；115 分享链接请使用 115 官方转存。",
      },
      {
        name: "tool",
        label: "下载工具",
        options: tools,
        value: "115 Open",
        required: true,
      },
      {
        name: "destination",
        label: "目标位置",
        options: ["inbox", "videos"],
        labels: ["暂存待确认", "直接入库"],
        value: "inbox",
        required: true,
      },
      {
        name: "media_type_id",
        label: "媒体类型",
        options: (account.media_types || []).map((type) => type.id),
        labels: (account.media_types || []).map((type) => type.label),
        value: (account.media_types || [])[0]?.id,
        required: true,
      },
      {
        name: "keyword",
        label: "检索关键词",
        type: "text",
        value: metadata.keyword || "",
        note: "来自本次搜索；手动提交时可留空。",
      },
      {
        name: "resource_title",
        label: "资源标题",
        type: "text",
        value: metadata.resource_title || "",
        note: "用于识别任务卡，不会修改下载文件名。",
      },
    ],
    true,
    async (values, password) => {
      const result = await perform(
        "download",
        {
          ...values,
          urls: values.urls
            .split(/\r?\n/)
            .map((s) => s.trim())
            .filter(Boolean),
          secondary_password: password,
        },
        "提交离线下载",
      );
      if (result.state === "unknown") return;
      await route("tasks");
    },
  );
}
function refreshDialog(path) {
  openOperation(
    "刷新文件缓存",
    "重新读取此目录的文件列表。",
    [{ name: "path", label: "目录", value: path, required: true }],
    true,
    (values, password) =>
      perform(
        "refresh",
        { ...values, secondary_password: password },
        `刷新缓存 ${values.path}`,
      ),
  );
}
function uploadDialog(path) {
  openOperation(
    "上传文件",
    `上传到 ${path}，单个文件最大 16 MB；同名文件不会覆盖。`,
    [{ name: "file", label: "选择文件", type: "file", required: true }],
    true,
    async (values, password) => {
      const file = values.file;
      if (!(file instanceof File) || !file.name)
        throw new Error("请选择一个文件");
      if (file.size > account.upload_limit)
        throw new Error("单个文件不能超过 16 MB");
      const headers = { "Content-Type": "application/octet-stream" };
      if (password)
        headers["X-Secondary-Password"] = btoa(
          Array.from(new TextEncoder().encode(password), (b) =>
            String.fromCharCode(b),
          ).join(""),
        );
      await busy(async () => {
        const result = await api(
          `/api/upload?${new URLSearchParams({ path, name: file.name })}`,
          file,
          { binary: true, headers },
        );
        render(result);
      });
      if (activeView === "files" && currentPath === path)
        await perform("browse", { path }).catch(showError);
    },
  );
}
async function settingsDialog() {
  if (dialogPending || !account) return;
  const epoch = ++dialogEpoch;
  if (!(await loadSession()) || epoch !== dialogEpoch || !account) return;
  openOperation(
    "工作台设置",
    "下载默认值与搜索源会保存到配置文件。账号和密码在服务器的 web 配置中管理。",
    [
      {
        name: "path",
        label: "默认下载目录",
        value: account.download_path,
        required: true,
      },
      {
        name: "tool",
        label: "默认下载工具",
        value: account.download_tool,
        required: true,
      },
      {
        name: "smartstrm_enabled",
        label: "下载完成后触发 SmartStrm",
        options: ["关闭", "开启"],
        value: account.smartstrm?.enabled ? "开启" : "关闭",
        note: "仅成功完成的新任务触发；同一轮多个完成任务合并为一次扫描。保存后立即生效。",
      },
      {
        name: "smartstrm_webhook_url",
        label: "SmartStrm Webhook 地址",
        type: "url",
        value: account.smartstrm?.webhook_url || "",
        note: "从 SmartStrm 系统设置复制地址，追加 ?task=115 指定已有任务。地址含密钥，请勿分享。",
      },
      {
        name: "sources",
        label: "允许的搜索源",
        value: account.allowed_sources.join(", "),
        note: "用逗号分隔，例如 baidu, aliyun, quark, magnet；留空表示不显示任何结果。",
      },
    ],
    true,
    async (values, password) => {
      await perform("settings", {
        path: values.path,
        tool: values.tool,
        smartstrm: {
          enabled: values.smartstrm_enabled === "开启",
          webhook_url: values.smartstrm_webhook_url.trim(),
        },
        allowed_sources: values.sources
          .split(/[,，]/)
          .map((s) => s.trim())
          .filter(Boolean),
        secondary_password: password,
      });
      await loadSession().catch(showError);
    },
  );
}
async function command(text) {
  text = text.trim();
  if (!text) return;
  if (!account) return;
  const match = text.match(/^(\/\S+)(?:\s+([\s\S]*))?$/);
  const verb = match ? match[1].toLowerCase() : "/search";
  const argument = match ? (match[2] || "").trim() : text;
  switch (verb) {
    case "/search":
      searchKeyword = argument;
      if (activeView !== "search") {
        if (globalThis.location) history.pushState(null, "", "#search");
        setView("search");
      }
      if (argument) {
        searchType = "";
        pages.delete("search");
        await perform("search", { keyword: argument });
      } else drawSearch(lastSearch);
      break;
    case "/download":
      await downloadDialog(argument);
      break;
    case "/tasks":
      await route("tasks");
      break;
    case "/help":
      route("commands");
      message(
        "/search 关键词 — 搜索影视资源\n/download [链接] — 将所选磁力或下载链接提交到 115 离线下载\n/tasks — 查看 OpenList 下载任务状态\n/help — 查看帮助\n\n普通文字会作为搜索关键词。提交后请在任务页跟踪状态；任务结果以 OpenList 实际目录内容为准。此页面仅用于检索、提交下载和查看任务，不提供文件管理操作。\n\n会话最长 8 小时；下载任务由 OpenList 继续执行。",
      );
      break;
    default:
      notice("不支持这个命令。输入 /help 查看支持的操作。", true);
  }
}
const commandCatalog = [
  ["/search", "搜索网盘资源 · 可添加关键词"],
  ["/download", "新建离线下载 · 可添加链接"],
  ["/tasks", "查看下载任务"],
  ["/help", "查看命令帮助"],
];
let suggestions = [];
let suggestionIndex = 0;
function hideSuggestions() {
  $("command-suggestions").hidden = true;
  $("message").setAttribute("aria-expanded", "false");
  $("message").removeAttribute("aria-activedescendant");
}
function selectSuggestion(index) {
  if (!suggestions[index]) return;
  $("message").value = `${suggestions[index][0]} `;
  hideSuggestions();
  $("message").focus();
}
function highlightSuggestion() {
  Array.from($("command-suggestions").children).forEach((node, index) => {
    node.setAttribute("aria-selected", String(index === suggestionIndex));
    if (index === suggestionIndex) {
      $("message").setAttribute("aria-activedescendant", node.id);
      node.scrollIntoView({ block: "nearest" });
    }
  });
}
function updateSuggestions() {
  const value = $("message").value.toLowerCase();
  suggestions = /^\/\S*$/.test(value)
    ? commandCatalog.filter(([name]) => name.startsWith(value))
    : [];
  if (!suggestions.length) {
    hideSuggestions();
    return;
  }
  suggestionIndex = 0;
  const list = $("command-suggestions");
  list.replaceChildren();
  suggestions.forEach(([name, description], index) => {
    const option = el("div", null, "command-option");
    option.id = `command-option-${index}`;
    option.setAttribute("role", "option");
    option.append(el("strong", name), el("span", description));
    option.addEventListener("pointerdown", (event) => event.preventDefault());
    option.addEventListener("click", () => selectSuggestion(index));
    list.append(option);
  });
  list.hidden = false;
  $("message").setAttribute("aria-expanded", "true");
  highlightSuggestion();
}
$("message").addEventListener("input", updateSuggestions);
$("message").addEventListener("blur", hideSuggestions);
$("message").addEventListener("keydown", (event) => {
  if (event.isComposing || $("command-suggestions").hidden) return;
  if (event.key === "Escape") {
    event.preventDefault();
    hideSuggestions();
  } else if (event.key === "ArrowDown" || event.key === "ArrowUp") {
    event.preventDefault();
    suggestionIndex =
      (suggestionIndex +
        (event.key === "ArrowDown" ? 1 : -1) +
        suggestions.length) %
      suggestions.length;
    highlightSuggestion();
  } else if (event.key === "Enter" || event.key === "Tab") {
    event.preventDefault();
    selectSuggestion(suggestionIndex);
  }
});
document
  .querySelectorAll("[data-command]")
  .forEach((node) =>
    node.addEventListener("click", () =>
      command(node.dataset.command).catch(showError),
    ),
  );
$("composer").addEventListener("submit", (event) => {
  event.preventDefault();
  hideSuggestions();
  const text = $("message").value;
  $("message").value = "";
  command(text).catch(showError);
});
$("login-form").addEventListener("submit", async (event) => {
  event.preventDefault();
  const form = event.currentTarget;
  const submit = form.querySelector("button");
  submit.disabled = true;
  authEpoch++;
  $("login-error").textContent = "";
  const values = Object.fromEntries(new FormData(form));
  form.elements.password.value = "";
  try {
    await api("/api/login", values);
    await loadSession();
    if (typeof window !== "undefined") await readRoute();
  } catch (e) {
    $("login-error").textContent = e.message;
  } finally {
    submit.disabled = false;
  }
});
$("logout").addEventListener("click", async () => {
  if (account?.auth_method === "pocket-id") {
    window.location.assign(
      "/oauth2/sign_out?rd=" + encodeURIComponent(window.location.origin + "/"),
    );
    return;
  }
  authEpoch++;
  dialogEpoch++;
  try {
    await api("/api/logout");
    loggedOut();
  } catch (e) {
    showError(e);
  }
});
function clearChat() {
  viewEpoch++;
  document
    .querySelectorAll("#chat > .message")
    .forEach((node) => node.remove());
  $("welcome").hidden = false;
  taskPanel = null;
  clearInterval(taskTimer);
  taskTimer = null;
}
$("clear-chat").addEventListener("click", clearChat);
$("mobile-logout").addEventListener("click", () => $("logout").click());
const bootstrapEpoch = authEpoch;
loadSession()
  .then((ready) => {
    if (ready && typeof window !== "undefined") readRoute();
  })
  .catch(() => {
    if (bootstrapEpoch === authEpoch) loggedOut();
  });

if (typeof window !== "undefined") {
  window.addEventListener("hashchange", readRoute);
  document.addEventListener("click", (event) => {
    const link = event.target.closest("a[href^='#']");
    if (
      !link ||
      event.ctrlKey ||
      event.metaKey ||
      event.shiftKey ||
      event.altKey ||
      event.button !== 0
    )
      return;
    if (link.hash === location.hash) {
      event.preventDefault();
      readRoute();
    }
  });
}
