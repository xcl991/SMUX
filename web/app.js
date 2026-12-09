"use strict";

const element = (id) => document.getElementById(id);
const number = new Intl.NumberFormat("en-US", { maximumFractionDigits: 1 });
const clock = new Intl.DateTimeFormat("en-US", { timeStyle: "medium" });
const colors = ["#5ee6b3", "#baabff"];
let samples = [];

function bytes(value) {
  if (!Number.isFinite(value)) return "—";
  const units = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit++;
  }
  return number.format(value) + " " + units[unit];
}

function percent(value, total) {
  return Number.isFinite(value) && total > 0 ? 100 * value / total : null;
}

function showPercent(value) {
  return Number.isFinite(value) ? number.format(value) + "%" : "—";
}

function rate(value) {
  return Number.isFinite(value) ? bytes(value) + "/s" : "—";
}

function graph(id, rows, start, end, series, fixedMax) {
  const canvas = element(id);
  const width = canvas.clientWidth;
  const height = canvas.clientHeight;
  if (!width || !height) return;
  const scale = window.devicePixelRatio || 1;
  canvas.width = Math.round(width * scale);
  canvas.height = Math.round(height * scale);
  const context = canvas.getContext("2d");
  context.scale(scale, scale);

  const top = 6;
  const bottom = height - 6;
  context.strokeStyle = "#28303c";
  for (const y of [top, (top + bottom) / 2, bottom]) {
    context.beginPath();
    context.moveTo(0, y);
    context.lineTo(width, y);
    context.stroke();
  }

  const maximum = fixedMax || Math.max(1, ...rows.flatMap((row) => series.map((read) => read(row) ?? 0)));
  for (const [index, read] of series.entries()) {
    let previous = null;
    context.strokeStyle = colors[index];
    context.fillStyle = colors[index];
    context.lineWidth = 2;
    for (const row of rows) {
      const value = read(row);
      if (!Number.isFinite(value)) {
        previous = null;
        continue;
      }
      const x = Math.max(2, Math.min(width - 2, width * (row.time - start) / (end - start)));
      const y = bottom - (bottom - top) * Math.min(1, value / maximum);
      if (previous && row.time - previous.time <= 15) {
        context.beginPath();
        context.moveTo(previous.x, previous.y);
        context.lineTo(x, y);
        context.stroke();
      } else {
        context.fillRect(x - 1, y - 1, 2, 2);
      }
      previous = { x, y, time: row.time };
    }
  }
}

function draw() {
  const latest = samples.at(-1);
  const end = latest?.time ?? Date.now() / 1000;
  const start = end - Number(element("range").value);
  const rows = samples.filter((sample) => sample.time >= start);
  graph("cpu-chart", rows, start, end, [(row) => row.cpu], 100);
  graph("ram-chart", rows, start, end, [(row) => percent(row.memUsed, row.memTotal)], 100);
  graph("disk-chart", rows, start, end, [(row) => percent(row.diskUsed, row.diskTotal)], 100);
  graph("net-chart", rows, start, end, [(row) => row.rx, (row) => row.tx]);
  if (!latest) return;

  element("cpu").textContent = showPercent(latest.cpu);
  element("ram").textContent = showPercent(percent(latest.memUsed, latest.memTotal));
  element("ram-detail").textContent = bytes(latest.memUsed) + " / " + bytes(latest.memTotal);
  element("disk").textContent = showPercent(percent(latest.diskUsed, latest.diskTotal));
  element("disk-detail").textContent = bytes(latest.diskUsed) + " / " + bytes(latest.diskTotal) + " · /";
  element("rx").textContent = rate(latest.rx);
  element("tx").textContent = rate(latest.tx);
  const uptime = latest.uptime;
  element("uptime").textContent = Number.isFinite(uptime)
    ? Math.floor(uptime / 86400) + "d " + Math.floor(uptime / 3600 % 24) + "h " + Math.floor(uptime / 60 % 60) + "m"
    : "—";
  element("updated").textContent = "Last sample at " + clock.format(latest.time * 1000);
}

function status(state, label) {
  const indicator = element("status");
  indicator.dataset.state = state;
  if (indicator.textContent !== label) indicator.textContent = label;
}

async function refresh() {
  const controller = new AbortController();
  const timeout = setTimeout(() => controller.abort(), 4000);
  try {
    const result = await fetch("/api/samples", { signal: controller.signal });
    if (!result.ok) throw new Error("HTTP " + result.status);
    samples = await result.json();
    const latest = samples.at(-1);
    if (!latest) status("pending", "Waiting for samples");
    else if (Date.now() / 1000 - latest.time > 20) status("offline", "Metrics are stale");
    else status("online", "Online");
    draw();
  } catch {
    status("offline", "Connection lost");
  } finally {
    clearTimeout(timeout);
    setTimeout(refresh, 5000);
  }
}

element("range").addEventListener("change", draw);
window.addEventListener("resize", draw);
draw();
refresh();
