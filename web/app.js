const $ = (id) => document.getElementById(id);
const page = new URL(location.href);
const defaultBase = page.origin + page.pathname.replace(/\/projects(?:\/index\.html|\/)?$/, "");
const baseKey = "opencad.project-server.base";
const tokenKey = (server) => "opencad.project-server.bearer:" + server;
const memory = new Map();
const session = {
  get(key) {
    try { return sessionStorage.getItem(key); } catch { return memory.get(key); }
  },
  set(key, value) {
    try {
      if (value) sessionStorage.setItem(key, value);
      else sessionStorage.removeItem(key);
    } catch {
      if (value) memory.set(key, value);
      else memory.delete(key);
    }
  },
};

function normalizeBase(input) {
  let url;
  try { url = new URL(input.trim()); } catch { /* Report the expected format below. */ }
  if (!url || !/^https?:\/\//i.test(input.trim()) || url.username || url.password ||
      url.href.includes("?") || url.href.includes("#")) {
    throw new Error("Enter an HTTP or HTTPS server URL with no credentials, query, or fragment.");
  }
  return url.origin + url.pathname.replace(/\/+$/, "");
}

let base = normalizeBase(session.get(baseKey) || defaultBase);
let token = session.get(tokenKey(base)) || "";
let projects = [];
let documents = [];
let revisions = [];
let projectID = page.searchParams.get("project") || "";
let path = page.searchParams.get("path") || "";
let ready = false;
let documentsReady = false;
let busy = false;
let stale = false;
let restoreRevision;

const projectRoute = () => "/projects/" + encodeURIComponent(projectID);
const project = () => projects.find(({ id }) => id === projectID);
const selected = () => documents.find((document) => document.path === path);

async function api(route, { query = {}, headers: extra = {}, ...options } = {}) {
  const url = new URL(base + "/api/v1" + route);
  url.search = new URLSearchParams(query);
  const headers = new Headers(extra);
  if (token) headers.set("Authorization", "Bearer " + token);

  let response;
  try {
    response = await fetch(url, {
      ...options, headers, credentials: "omit", cache: "no-store", redirect: "error",
    });
  } catch {
    $("connection").open = true;
    throw new Error("Could not reach the API. Check the server URL and proxy. For a separate origin, check CORS and use HTTPS if this page uses HTTPS.");
  }
  if (response.ok) return response;
  const messages = {
    401: "The API requires a valid bearer token. Check the server connection.",
    403: "The server refused this request. Check the server connection and access settings.",
    404: "The requested project, file, or revision was not found. Check the link or refresh.",
    409: "The request conflicts with existing project data.",
    412: "The current version changed. Refresh and review it before trying again.",
    413: "The selected file is larger than the server allows.",
  };
  if (response.status === 401 || response.status === 403) $("connection").open = true;
  if (response.status === 412) stale = true;
  if (response.status === 400) {
    const result = await response.json().catch(() => null);
    if (typeof result?.error === "string" && result.error.length <= 240) throw new Error(result.error);
  }
  throw new Error(messages[response.status] || `The API returned HTTP ${response.status}.`);
}

async function json(route, options) {
  const response = await api(route, options);
  try { return await response.json(); } catch {
    throw new Error("The server did not return API JSON. Check the server base URL and proxy routing.");
  }
}

function quote(version) {
  if (typeof version !== "string" || !/^[\x21\x23-\x7E\x80-\xFF]+$/.test(version)) {
    throw new Error("The server did not provide a usable version token.");
  }
  return '"' + version + '"';
}

function permalink(id, file) {
  const url = new URL(location.href);
  url.search = "";
  url.hash = "";
  if (id) url.searchParams.set("project", id);
  if (id && file) url.searchParams.set("path", file);
  return url;
}

function setLink(replace = false) {
  const url = permalink(projectID, path);
  if (url.href !== location.href) {
    history[replace ? "replaceState" : "pushState"](null, "", url);
  }
}

function make(tag, label, className) {
  const node = document.createElement(tag);
  if (label != null) node.textContent = label;
  if (className) node.className = className;
  return node;
}

function fillLinks(list, data, label, target, current, action, currentType) {
  $(list).replaceChildren(...data.map((entry) => {
    const item = make("li");
    const a = make("a", label(entry));
    a.href = target(entry);
    if (current(entry)) a.setAttribute("aria-current", currentType);
    a.addEventListener("click", (event) => {
      if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey || event.button !== 0) return;
      event.preventDefault();
      perform(() => action(entry));
    });
    item.append(a);
    return item;
  }));
}

function renderProjects() {
  $("create").hidden = !ready;
  $("project-empty").hidden = !ready || projects.length > 0;
  fillLinks("project-list", projects, ({ name }) => name, ({ id }) => permalink(id),
    ({ id }) => id === projectID, ({ id }) => choose(id), "location");
}

function renderDocuments() {
  $("documents").hidden = !project();
  $("project-title").textContent = project()?.name || "";
  $("upload").hidden = !documentsReady;
  $("document-empty").hidden = !documentsReady || documents.length > 0;
  fillLinks("document-list", documents, ({ path }) => path, ({ path }) => permalink(projectID, path),
    (entry) => entry.path === path, (entry) => choose(projectID, entry.path), "page");
  $("document").hidden = !selected();
  $("document-title").textContent = path;
  $("document-version").textContent = selected() ? "Current version " + selected().version : "";
}

function revisionButton(label, className, action) {
  const button = make("button", label, className);
  button.type = "button";
  button.addEventListener("click", () => perform(action));
  return button;
}

function renderHistory(loaded = false) {
  $("history-empty").hidden = !loaded || revisions.length > 0;
  $("history").replaceChildren(...revisions.map(({ id, message, created }) => {
    const item = make("li");
    item.append(make("strong", message || "Revision"));
    const timestamp = new Date(created);
    const validTime = Number.isFinite(timestamp.getTime());
    const when = make(validTime ? "time" : "span", validTime ? timestamp.toLocaleString() : (created || ""));
    if (validTime) when.dateTime = timestamp.toISOString();
    const info = make("p", null, "hint");
    info.append(when, when.textContent ? " · " : "", make("code", id));
    const actions = make("div", null, "actions");
    actions.append(
      revisionButton("Open version", "secondary", () => openFile(id)),
      revisionButton("Download version", "secondary", () => download(id)),
      restoreButton(id),
    );
    item.append(info, actions);
    return item;
  }));
}

function restoreButton(revision) {
  const button = make("button", "Restore", "secondary restore");
  button.type = "button";
  button.addEventListener("click", () => {
    if (busy || stale || !selected()) return;
    restoreRevision = revision;
    $("restore-description").textContent =
      `Make revision ${revision} of “${path}” the current file. This creates a new version and keeps the existing history.`;
    $("restore-form").reset();
    $("restore-message").setCustomValidity("");
    $("restore-dialog").showModal();
  });
  return button;
}

function updateControls() {
  for (const id of ["connection-controls", "create-controls", "refresh", "open-current", "download-current"]) {
    $(id).disabled = busy;
  }
  $("upload-controls").disabled = busy || stale;
  for (const button of $("history").querySelectorAll("button")) {
    button.disabled = busy || (stale && button.classList.contains("restore"));
  }
  for (const link of document.querySelectorAll(".item-list a")) {
    if (busy) link.setAttribute("aria-disabled", "true");
    else link.removeAttribute("aria-disabled");
  }
  $("sign-out").disabled = !token;
  $("auth-state").textContent = token ? "· Token set" : "";
}

function announce(message) {
  $("status").textContent = message;
}

async function perform(work) {
  if (busy) return;
  const previousFocus = document.activeElement;
  busy = true;
  updateControls();
  $("error").textContent = "";
  announce("Working…");
  try {
    await work();
    if ($("status").textContent === "Working…") announce("");
  } catch (error) {
    if ($("status").textContent === "Working…") announce("");
    $("error").textContent = error.message;
  } finally {
    busy = false;
    updateControls();
    if (document.activeElement === document.body && previousFocus?.isConnected) previousFocus.focus();
  }
}

function clearPreview() {
  $("preview").hidden = true;
  $("preview-text").textContent = "";
}

async function loadHistory() {
  revisions = [];
  renderHistory();
  if (selected()) {
    ({ revisions } = await json(projectRoute() + "/history", { query: { path } }));
    renderHistory(true);
  }
}

async function loadDocuments() {
  documentsReady = false;
  documents = [];
  renderDocuments();
  if (!project()) {
    if (projectID) throw new Error("This project was not found on the connected server.");
    return;
  }
  ({ documents } = await json(projectRoute() + "/documents"));
  documentsReady = true;
  renderDocuments();
  if (path && !selected()) throw new Error("This document was not found in the project.");
  await loadHistory();
}

async function refresh() {
  clearPreview();
  // Retain a failed write's stale flag until a new listing is actually read.
  try {
    ({ projects } = await json("/projects"));
  } catch (error) {
    ready = false;
    projects = [];
    documents = [];
    documentsReady = false;
    renderProjects();
    renderDocuments();
    throw error;
  }
  ready = true;
  renderProjects();
  await loadDocuments();
  stale = false;
}

async function choose(id, file = "") {
  const sameProject = projectID === id;
  projectID = id;
  path = file;
  clearPreview();
  $("upload-path").value = path;
  setLink();
  renderProjects();
  if (sameProject && documentsReady) {
    renderDocuments();
    $(path && selected() ? "document-title" : "project-title").focus();
    await loadHistory();
  } else {
    $("upload").reset();
    await loadDocuments();
    $("upload-path").value = path;
    $(path && selected() ? "document-title" : "project-title").focus();
  }
}

function fileResponse(revision) {
  const query = revision === undefined ? { path } : { path, revision };
  return api(projectRoute() + "/file", { query });
}

async function openFile(revision) {
  clearPreview();
  const response = await fileResponse(revision);
  const etag = response.headers.get("ETag");
  if (!etag) throw new Error("The response is missing a readable ETag. For a separate origin, expose ETag in the server's CORS settings.");
  const blob = await response.blob();
  const sample = new Uint8Array(await blob.slice(0, 131072).arrayBuffer());
  let preview;
  if (!sample.includes(0)) {
    try {
      preview = new TextDecoder("utf-8", { fatal: true }).decode(sample, { stream: blob.size > sample.length });
    } catch { /* Non-UTF-8 files are downloadable but have no text preview. */ }
  }
  $("preview-title").textContent = revision === undefined ? "Current file preview" : "Version preview";
  const size = new Intl.NumberFormat().format(blob.size) + " bytes";
  $("preview-note").textContent = preview === undefined
    ? `${size} · ${etag} · No text preview. Download the file to open it in your desktop app.`
    : `${size} · ${etag}${blob.size > sample.length ? " · Showing the first 128 KiB." : ""}`;
  $("preview-text").textContent = preview ?? "";
  $("preview-text").hidden = preview === undefined;
  $("preview").hidden = false;
  $("preview-title").focus();
}

async function download(revision) {
  const response = await fileResponse(revision);
  const bytes = await response.blob();
  const url = URL.createObjectURL(bytes);
  const anchor = document.createElement("a");
  anchor.href = url;
  anchor.download = path.split("/").at(-1) || "document";
  document.body.append(anchor);
  anchor.click();
  anchor.remove();
  setTimeout(() => URL.revokeObjectURL(url), 30000);
  announce("Download ready.");
}

function named(query, message) {
  const name = message.trim();
  if (!name) return query;
  if (new TextEncoder().encode(name).length > 200 || /[\p{Cc}\u2028\u2029]/u.test(name)) {
    throw new Error("Use a single-line version name of up to 200 UTF-8 bytes with no control characters.");
  }
  return { ...query, message: name };
}

async function restore(revision, message) {
  if (!selected() || stale) return;
  const version = selected().version;
  const result = await json(projectRoute() + "/restore", {
    method: "POST", query: named({ path, revision }, message), headers: { "If-Match": quote(version) },
  });
  announce(`Restored “${path}” as version ${result.version}.`);
  clearPreview();
  await loadDocuments();
}

$("cancel-restore").addEventListener("click", () => $("restore-dialog").close());
$("restore-form").addEventListener("submit", (event) => {
  event.preventDefault();
  const input = $("restore-message");
  try {
    named({}, input.value);
  } catch (error) {
    input.setCustomValidity(error.message);
    input.reportValidity();
    return;
  }
  $("restore-dialog").close();
  perform(() => restore(restoreRevision, input.value));
});
$("restore-message").addEventListener("input", (event) => event.target.setCustomValidity(""));

$("base").value = base;
$("upload-path").value = path;
$("connect").addEventListener("submit", (event) => {
  event.preventDefault();
  perform(async () => {
    const next = normalizeBase($("base").value);
    const nextToken = $("token").value.trim();
    if (nextToken && (!/^[A-Za-z0-9._~+/=-]+$/.test(nextToken) || nextToken.length > 1024)) {
      throw new Error("Enter only the bearer token, without the Bearer prefix or spaces.");
    }
    if (next !== base && ready) {
      // A link from the old connection is not a selection on the new server.
      projectID = "";
      path = "";
      $("upload").reset();
      setLink(true);
    }
    base = next;
    session.set(baseKey, base);
    if (nextToken) session.set(tokenKey(base), nextToken);
    token = nextToken || session.get(tokenKey(base)) || "";
    $("base").value = base;
    $("token").value = "";
    await refresh();
    announce("Connected.");
  });
});

$("sign-out").addEventListener("click", () => perform(async () => {
  session.set(tokenKey(base), "");
  token = "";
  $("token").value = "";
  announce("Token cleared.");
  await refresh();
}));

$("refresh").addEventListener("click", () => perform(async () => {
  await refresh();
  announce("Project list refreshed.");
}));

$("create").addEventListener("submit", (event) => {
  event.preventDefault();
  perform(async () => {
    const name = $("project-name").value.trim();
    if (!name) throw new Error("Enter a project name.");
    const created = await json("/projects", {
      method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ name }),
    });
    projects = [...projects, created];
    $("create").reset();
    announce(`Created project “${created.name}”.`);
    await choose(created.id);
  });
});

$("local-file").addEventListener("change", () => {
  if (!$("upload-path").value) $("upload-path").value = $("local-file").files[0]?.name || "";
});

$("upload").addEventListener("submit", (event) => {
  event.preventDefault();
  perform(async () => {
    if (stale || !documentsReady) return;
    const file = $("local-file").files[0];
    const destination = $("upload-path").value;
    if (!file || !destination.trim()) throw new Error("Choose a file and enter its project path.");
    const query = named({ path: destination }, $("upload-message").value);
    const current = documents.find(({ path }) => path === destination);
    const headers = { "Content-Type": "application/octet-stream" };
    if (current) {
      if (!confirm(`Upload a new version of “${destination}”?`)) return;
      headers["If-Match"] = quote(current.version);
    } else {
      headers["If-None-Match"] = "*";
    }
    const result = await json(projectRoute() + "/file", {
      method: "PUT", query,
      body: file, headers,
    });
    $("upload").reset();
    path = destination;
    $("upload-path").value = path;
    setLink();
    clearPreview();
    announce(`Uploaded “${path}” as version ${result.version}.`);
    await loadDocuments();
  });
});

$("open-current").addEventListener("click", () => perform(() => openFile()));
$("download-current").addEventListener("click", () => perform(() => download()));
window.addEventListener("popstate", () => location.reload());

perform(refresh);
