"use strict";

const POLL_MS = 5000;
const state = { range: 180, nodes: [], now: 0, modal: null, stale: false };
const cards = new Map(); // id -> { el, refs }

const $ = (sel, root = document) => root.querySelector(sel);
const el = (tag, cls, text) => {
  const n = document.createElement(tag);
  if (cls) n.className = cls;
  if (text != null) n.textContent = text;
  return n;
};

/* ------------------------------ formatting ------------------------------ */
function fmtBytes(n) {
  if (n == null || !isFinite(n)) return "—";
  const u = ["B", "KB", "MB", "GB", "TB", "PB"];
  let i = 0;
  while (n >= 1024 && i < u.length - 1) { n /= 1024; i++; }
  return (n >= 100 || i === 0 ? n.toFixed(0) : n.toFixed(1)) + " " + u[i];
}
function fmtRate(n) { return n == null ? "—" : fmtBytes(n) + "/s"; }
function fmtPct(x) { return x == null || !isFinite(x) ? "—" : Math.round(x) + "%"; }
function fmtUptime(s) {
  if (s == null || !isFinite(s)) return "—";
  s = Math.floor(s);
  const d = Math.floor(s / 86400), h = Math.floor((s % 86400) / 3600), m = Math.floor((s % 3600) / 60);
  if (d > 0) return `${d}d ${h}h`;
  if (h > 0) return `${h}h ${m}m`;
  return `${m}m`;
}
function sevClass(p) { return p == null ? "" : p >= 90 ? "bad" : p >= 70 ? "warn" : "good"; }
function sevColor(p) { return p == null ? "#4f8cff" : p >= 90 ? "#f2555a" : p >= 70 ? "#e3a81a" : "#2fb463"; }

function window_(history) {
  const n = state.range;
  return history.length > n ? history.slice(history.length - n) : history.slice();
}
function latest(history) { return history.length ? history[history.length - 1] : null; }
function pct(used, total) { return used != null && total ? (used / total) * 100 : null; }

/* ------------------------------- charts -------------------------------- */
function setupCanvas(canvas, h) {
  const dpr = window.devicePixelRatio || 1;
  const w = canvas.clientWidth || 300;
  canvas.width = Math.round(w * dpr);
  canvas.height = Math.round(h * dpr);
  const ctx = canvas.getContext("2d");
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  return { ctx, w, h };
}

function drawSeries(canvas, values, opts) {
  const o = opts || {};
  const { ctx, w, h } = setupCanvas(canvas, canvas.clientHeight || 30);
  ctx.clearRect(0, 0, w, h);
  const pad = o.pad || 2;
  const max = o.max != null ? o.max : Math.max(1, ...values.filter((v) => v != null));
  const color = o.color || "#4f8cff";

  // gridlines
  if (o.grid) {
    ctx.strokeStyle = "rgba(255,255,255,.05)";
    ctx.lineWidth = 1;
    for (let g = 0; g <= 2; g++) {
      const y = pad + ((h - pad * 2) * g) / 2;
      ctx.beginPath(); ctx.moveTo(0, y); ctx.lineTo(w, y); ctx.stroke();
    }
  }

  const n = values.length;
  if (n < 2) return;
  const x = (i) => (w * i) / (n - 1);
  const y = (v) => h - pad - ((h - pad * 2) * Math.min(v, max)) / max;

  // fill
  if (o.fill) {
    ctx.beginPath();
    let started = false;
    for (let i = 0; i < n; i++) {
      if (values[i] == null) continue;
      if (!started) { ctx.moveTo(x(i), h); ctx.lineTo(x(i), y(values[i])); started = true; }
      else ctx.lineTo(x(i), y(values[i]));
    }
    if (started) {
      ctx.lineTo(x(n - 1), h); ctx.closePath();
      const grad = ctx.createLinearGradient(0, 0, 0, h);
      grad.addColorStop(0, color + "33"); grad.addColorStop(1, color + "00");
      ctx.fillStyle = grad; ctx.fill();
    }
  }

  // line
  ctx.beginPath();
  ctx.lineWidth = o.width || 1.8;
  ctx.strokeStyle = color;
  ctx.lineJoin = "round";
  let drawing = false;
  for (let i = 0; i < n; i++) {
    if (values[i] == null) { drawing = false; continue; }
    if (!drawing) { ctx.moveTo(x(i), y(values[i])); drawing = true; }
    else ctx.lineTo(x(i), y(values[i]));
  }
  ctx.stroke();
}

/* -------------------------------- cards -------------------------------- */
function metricRow(label) {
  const row = el("div", "metric");
  const top = el("div", "metric-top");
  const lbl = el("span", "lbl", label);
  const val = el("span", "val");
  top.append(lbl, val);
  const bar = el("div", "bar");
  const fill = el("span");
  bar.append(fill);
  row.append(top, bar);
  return { row, val, fill };
}

function buildCard(node) {
  const el_ = el("div", "card");
  el_.dataset.id = node.id;

  const head = el("div", "card-head");
  const nodeBox = el("div", "node");
  const status = el("span", "status");
  const name = el("span", "name", node.name);
  nodeBox.append(status, name);
  const uptime = el("span", "uptime");
  head.append(nodeBox, uptime);

  const cpu = metricRow("CPU");
  const mem = metricRow("Memory");
  const disk = metricRow("Disk");

  const foot = el("div", "card-foot");
  const net = el("div", "net");
  const rx = el("span"); rx.innerHTML = '<span class="arrow">↓</span> <b></b>';
  const tx = el("span"); tx.innerHTML = '<span class="arrow">↑</span> <b></b>';
  net.append(rx, tx);
  const spark = el("canvas", "spark");
  foot.append(net, spark);

  el_.append(head, cpu.row, mem.row, disk.row, foot);
  el_.addEventListener("click", () => openModal(node.id));

  const refs = { status, name, uptime, cpu, mem, disk,
    rxv: rx.querySelector("b"), txv: tx.querySelector("b"), spark };
  return { el: el_, refs };
}

function updateCard(entry, node) {
  const r = entry.refs;
  const last = latest(node.history) || {};
  entry.el.classList.toggle("offline", !node.online);
  r.status.className = "status " + (node.online ? "on" : "off");
  r.name.textContent = node.name;
  r.uptime.textContent = node.online ? "up " + fmtUptime(last.uptime) : "offline";

  const cpu = node.online ? last.cpu : null;
  const memP = node.online ? pct(last.memUsed, last.memTotal) : null;
  const diskP = node.online ? pct(last.diskUsed, last.diskTotal) : null;

  r.cpu.val.textContent = fmtPct(cpu);
  r.cpu.fill.style.width = (cpu || 0) + "%";
  r.cpu.fill.className = sevClass(cpu);

  r.mem.val.innerHTML = fmtPct(memP) + ` <small>${fmtBytes(last.memUsed)} / ${fmtBytes(last.memTotal)}</small>`;
  r.mem.fill.style.width = (memP || 0) + "%";
  r.mem.fill.className = sevClass(memP);

  r.disk.val.innerHTML = fmtPct(diskP) + ` <small>${fmtBytes(last.diskUsed)} / ${fmtBytes(last.diskTotal)}</small>`;
  r.disk.fill.style.width = (diskP || 0) + "%";
  r.disk.fill.className = sevClass(diskP);

  r.rxv.textContent = node.online ? fmtRate(last.rx) : "—";
  r.txv.textContent = node.online ? fmtRate(last.tx) : "—";

  const series = window_(node.history).map((s) => s.cpu);
  drawSeries(r.spark, series, { max: 100, color: sevColor(cpu), fill: true, width: 1.6 });
}

/* ------------------------------- render -------------------------------- */
function sortNodes(nodes) {
  return nodes.slice().sort((a, b) =>
    (b.online - a.online) || a.name.localeCompare(b.name));
}

function renderSummary(nodes) {
  const total = nodes.length;
  const online = nodes.filter((n) => n.online).length;
  const live = nodes.filter((n) => n.online).map((n) => latest(n.history) || {});
  const cpus = live.map((l) => l.cpu).filter((v) => v != null);
  const avgCpu = cpus.length ? cpus.reduce((a, b) => a + b, 0) / cpus.length : null;
  const memUsed = live.reduce((a, l) => a + (l.memUsed || 0), 0);
  const memTotal = live.reduce((a, l) => a + (l.memTotal || 0), 0);

  const tiles = [
    { k: "Servers", v: String(total) },
    { k: "Online", v: `<span class="dot" style="color:var(--good)">●</span> ${online}` },
    { k: "Offline", v: `<span class="dot" style="color:var(--faint)">●</span> ${total - online}` },
    { k: "Avg CPU", v: fmtPct(avgCpu) },
    { k: "Memory", v: `${fmtBytes(memUsed)} <small>/ ${fmtBytes(memTotal)}</small>` },
  ];
  const root = $("#summary");
  root.innerHTML = "";
  for (const t of tiles) {
    const s = el("div", "stat");
    s.append(el("div", "k", t.k));
    const v = el("div", "v"); v.innerHTML = t.v;
    s.append(v);
    root.append(s);
  }
}

function renderGrid(nodes) {
  const grid = $("#grid");
  const empty = $("#empty");

  if (!nodes.length) {
    if (empty) {
      empty.innerHTML = "";
      empty.append(el("p", null, "No servers reporting yet."));
      const hint = el("p", "hint", "Add one with the agent prompt — it appears here within seconds.");
      empty.append(hint);
    }
    for (const [, e] of cards) e.el.remove();
    cards.clear();
    return;
  }
  if (empty) empty.remove();

  const ordered = sortNodes(nodes);
  const seen = new Set();
  let prev = null;
  for (const node of ordered) {
    seen.add(node.id);
    let entry = cards.get(node.id);
    if (!entry) { entry = buildCard(node); cards.set(node.id, entry); }
    updateCard(entry, node);
    // keep DOM order aligned with sort
    if (prev) { if (prev.nextSibling !== entry.el) grid.insertBefore(entry.el, prev.nextSibling); }
    else if (grid.firstChild !== entry.el) grid.insertBefore(entry.el, grid.firstChild);
    prev = entry.el;
  }
  for (const [id, e] of cards) {
    if (!seen.has(id)) { e.el.remove(); cards.delete(id); }
  }
}

/* -------------------------------- modal -------------------------------- */
function openModal(id) { state.modal = id; renderModal(); $("#modal").hidden = false; }
function closeModal() { state.modal = null; $("#modal").hidden = true; }

const CHARTS = [
  { key: "cpu", title: "CPU", max: 100, fmt: fmtPct, pick: (s) => s.cpu },
  { key: "mem", title: "Memory", max: 100, fmt: fmtPct, pick: (s) => pct(s.memUsed, s.memTotal) },
  { key: "disk", title: "Disk", max: 100, fmt: fmtPct, pick: (s) => pct(s.diskUsed, s.diskTotal) },
  { key: "rx", title: "Download", max: null, fmt: fmtRate, pick: (s) => s.rx, color: "#4f8cff" },
  { key: "tx", title: "Upload", max: null, fmt: fmtRate, pick: (s) => s.tx, color: "#7db0ff" },
];

function renderModal() {
  if (state.modal == null) return;
  const node = state.nodes.find((n) => n.id === state.modal);
  if (!node) { closeModal(); return; }
  const last = latest(node.history) || {};
  $("#modal-title").textContent = node.name;
  $("#modal-sub").textContent = node.online
    ? `online · up ${fmtUptime(last.uptime)} · ${node.history.length} samples`
    : "offline";

  const body = $("#modal-body");
  body.innerHTML = "";
  const win = window_(node.history);
  for (const c of CHARTS) {
    const series = win.map(c.pick);
    const cur = series.length ? series[series.length - 1] : null;
    const wrap = el("div", "chart");
    const h = el("h3");
    h.append(el("span", null, c.title));
    h.append(el("span", null, c.fmt(cur)));
    const canvas = el("canvas");
    wrap.append(h, canvas);
    body.append(wrap);
    const color = c.color || sevColor(cur);
    drawSeries(canvas, series, { max: c.max, color, fill: true, grid: true, width: 1.8 });
  }
}

/* --------------------------------- data -------------------------------- */
async function poll() {
  try {
    const res = await fetch("/api/nodes", { headers: { Accept: "application/json" } });
    if (res.redirected && /\/gw\/login/.test(res.url)) { location.href = "/gw/login"; return; }
    if (res.status === 401 || res.status === 403) { location.href = "/gw/login"; return; }
    if (!res.ok) throw new Error("http " + res.status);
    const data = await res.json();
    state.nodes = data.nodes || [];
    state.now = data.now || 0;
    setStale(false);
    renderSummary(state.nodes);
    renderGrid(state.nodes);
    if (state.modal != null) renderModal();
    $("#foot-status").textContent =
      `${state.nodes.length} server${state.nodes.length === 1 ? "" : "s"} · updated ${new Date().toLocaleTimeString()}`;
  } catch (e) {
    setStale(true);
    $("#foot-status").textContent = "connection lost — retrying…";
  }
}

function setStale(s) {
  state.stale = s;
  const pulse = $("#pulse");
  pulse.classList.toggle("stale", s);
  pulse.textContent = s ? "offline" : "live";
}

/* --------------------------------- init -------------------------------- */
function init() {
  document.querySelectorAll(".range-btn").forEach((btn) => {
    btn.addEventListener("click", () => {
      document.querySelectorAll(".range-btn").forEach((b) => b.classList.remove("is-active"));
      btn.classList.add("is-active");
      state.range = parseInt(btn.dataset.range, 10);
      renderGrid(state.nodes);
      if (state.modal != null) renderModal();
    });
  });
  document.querySelectorAll("[data-close]").forEach((n) => n.addEventListener("click", closeModal));
  document.addEventListener("keydown", (e) => { if (e.key === "Escape") closeModal(); });
  window.addEventListener("resize", () => { if (state.modal != null) renderModal(); });

  poll();
  setInterval(poll, POLL_MS);
}

init();
