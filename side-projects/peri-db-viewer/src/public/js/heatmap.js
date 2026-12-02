(function() { "use strict";

var DEFAULT_CWD = "/Users/mino/code/peri";
var HEAT_STOPS = [
  { at: 0, rgb: [237, 240, 245] },
  { at: 0.5, rgb: [245, 158, 11] },
  { at: 1, rgb: [220, 38, 38] },
];
var UNREAD_COLOR = "#c4c9d4";

var currentData = null;
var nodeIndex = new Map();
var expanded = new Set();
var initialized = false;
var loading = false;

window.originalOnPageActivateHeatmap = window.onPageActivate;
window.onPageActivate = function(pageName) {
  if (window.originalOnPageActivateHeatmap) window.originalOnPageActivateHeatmap(pageName);
  if (pageName === "file-heat" && !initialized) {
    initialized = true;
    initPage();
  }
};

function normalizeCwd(cwd) {
  if (!cwd) return "";
  if (cwd === "/") return cwd;
  return cwd.replace(/\/+$/, "");
}

function formatNumber(value) {
  return Number(value || 0).toLocaleString("en-US");
}

function formatElapsed(ms) {
  if (typeof ms !== "number" || !isFinite(ms)) return "-";
  return ms < 1000 ? Math.round(ms) + " ms" : (ms / 1000).toFixed(1) + " s";
}

function formatShare(value, total) {
  if (!total || total <= 0) return "0%";
  var pct = value / total * 100;
  if (pct >= 1) return pct.toFixed(1) + "%";
  if (pct >= 0.01) return pct.toFixed(2) + "%";
  return pct.toFixed(3) + "%";
}

function bindEvents() {
  document.getElementById("heat-analyze").addEventListener("click", runAnalysis);
  document.getElementById("heat-days").addEventListener("change", function() {
    document.getElementById("heat-analyze").textContent = "Analyze";
    runAnalysis();
  });
  document.getElementById("heat-cwd").addEventListener("change", function() {
    document.getElementById("heat-analyze").textContent = "Analyze";
  });
  document.getElementById("heat-unread").addEventListener("change", function() {
    document.getElementById("heat-analyze").textContent = "Analyze";
    runAnalysis();
  });
  document.getElementById("heat-tree").addEventListener("click", function(event) {
    var target = event.target;
    var row = target && target.closest ? target.closest(".heat-row") : null;
    if (!row || row.getAttribute("data-kind") !== "dir") return;
    toggleDir(row);
  });
}

async function initPage() {
  bindEvents();
  var select = document.getElementById("heat-cwd");
  try {
    var cwds = await window.api.get("/api/cwds");
    if (cwds && cwds.error) {
      showError(cwds.error);
      return;
    }
    if (!Array.isArray(cwds) || cwds.length === 0) {
      showEmpty("No working directories found in this database.");
      return;
    }
    var defaultCwd = normalizeCwd(DEFAULT_CWD);
    var selected = "";
    select.innerHTML = "";
    cwds.forEach(function(cwd) {
      var option = document.createElement("option");
      option.value = cwd;
      option.textContent = cwd;
      if (!selected && normalizeCwd(cwd) === defaultCwd) selected = cwd;
      select.appendChild(option);
    });
    select.value = selected || cwds[0];
    runAnalysis();
  } catch (e) {
    showError(String(e && e.message ? e.message : e));
  }
}

async function runAnalysis() {
  if (loading) return;
  var select = document.getElementById("heat-cwd");
  var daysSelect = document.getElementById("heat-days");
  var unreadToggle = document.getElementById("heat-unread");
  var button = document.getElementById("heat-analyze");
  var cwd = select.value;
  var days = daysSelect.value;
  var includeUnread = unreadToggle.checked ? "1" : "0";
  if (!cwd) return;
  loading = true;
  select.disabled = true;
  daysSelect.disabled = true;
  unreadToggle.disabled = true;
  button.disabled = true;
  button.textContent = "Analyzing...";
  showStatus("Scanning assistant messages for " + cwd + " (last " + days + " days) ...", false);
  try {
    var data = await window.api.get("/api/read-heatmap?cwd=" + encodeURIComponent(cwd) + "&days=" + encodeURIComponent(days) + "&includeUnread=" + includeUnread);
    if (!data || data.error) {
      showError(data && data.error ? data.error : "Request failed");
      return;
    }
    currentData = data;
    nodeIndex = new Map();
    indexNode(data.root);
    renderSummary(data);
    renderLegend();
    renderTree(data);
    showStatus(data.scanTruncated ? "File scan truncated; unread totals are incomplete." : "", false);
    button.textContent = "Refresh";
  } catch (e) {
    showError(String(e && e.message ? e.message : e));
  } finally {
    loading = false;
    select.disabled = false;
    daysSelect.disabled = false;
    unreadToggle.disabled = false;
    button.disabled = false;
    if (button.textContent === "Analyzing...") button.textContent = currentData ? "Refresh" : "Analyze";
  }
}

function showStatus(message, isError) {
  var el = document.getElementById("heat-status");
  el.textContent = message;
  el.className = "heat-status" + (isError ? " error" : "");
  el.style.display = message ? "inline" : "none";
}

function clearResults() {
  document.getElementById("heat-summary").innerHTML = "";
  document.getElementById("heat-legend").innerHTML = "";
  document.getElementById("heat-tree").innerHTML = "";
}

function showError(message) {
  showStatus("Error: " + message, true);
  clearResults();
  var empty = document.createElement("div");
  empty.className = "empty-state";
  empty.textContent = message;
  document.getElementById("heat-tree").appendChild(empty);
}

function showEmpty(message) {
  showStatus("", false);
  clearResults();
  var empty = document.createElement("div");
  empty.className = "empty-state";
  empty.textContent = message;
  document.getElementById("heat-tree").appendChild(empty);
}

function renderSummary(data) {
  var container = document.getElementById("heat-summary");
  container.innerHTML = "";
  var cards = [
    { label: "Window", value: "Last " + (data.days || 14) + " days" },
    { label: "Total Reads", value: formatNumber(data.totalReads) },
    { label: "Read Files", value: formatNumber(data.files) },
    { label: "Unread Files", value: formatNumber(data.unreadFiles) },
    { label: "Total Files", value: formatNumber(data.totalFiles) },
    { label: "Directories", value: formatNumber(data.dirs) },
    { label: "Worktree Reads", value: formatNumber(data.worktreeReads) },
    { label: "Worktrees", value: formatNumber(data.worktrees) },
    { label: "Outside CWD", value: formatNumber(data.externalReads) },
    { label: "No Path", value: formatNumber(data.pathlessReads) },
    { label: "Elapsed", value: formatElapsed(data.elapsedMs) },
  ];
  cards.forEach(function(item) {
    var card = document.createElement("div");
    card.className = "stat-card";
    var label = document.createElement("div");
    label.className = "stat-label";
    label.textContent = item.label;
    var value = document.createElement("div");
    value.className = "stat-value";
    value.textContent = item.value;
    card.appendChild(label);
    card.appendChild(value);
    container.appendChild(card);
  });
}

function renderLegend() {
  var legend = document.getElementById("heat-legend");
  legend.innerHTML = "";
  var cold = document.createElement("span");
  cold.className = "heat-legend-label";
  cold.textContent = "Cold";
  var bar = document.createElement("span");
  bar.className = "heat-legend-bar";
  var hot = document.createElement("span");
  hot.className = "heat-legend-label";
  hot.textContent = "Hot";
  var note = document.createElement("span");
  note.className = "heat-legend-note";
  note.textContent = "log1p-scaled reads (denominator = root total)";
  var mergeNote = document.createElement("span");
  mergeNote.className = "heat-legend-note";
  mergeNote.textContent = "worktree paths merged into repo-relative paths";
  var unread = document.createElement("span");
  unread.className = "heat-legend-unread";
  unread.textContent = "Unread (0)";
  legend.appendChild(cold);
  legend.appendChild(bar);
  legend.appendChild(hot);
  legend.appendChild(note);
  legend.appendChild(mergeNote);
  legend.appendChild(unread);
}

function indexNode(node) {
  nodeIndex.set(node.path, node);
  if (node.kind === "dir") node.children.forEach(indexNode);
}

function heatScale(value, total) {
  if (!total || total <= 0 || value <= 0) return 0;
  var max = Math.log1p(total);
  if (max <= 0) return 0;
  return Math.min(1, Math.max(0, Math.log1p(value) / max));
}

function heatRgb(t) {
  var clamped = Math.min(1, Math.max(0, t));
  for (var i = 1; i < HEAT_STOPS.length; i++) {
    var left = HEAT_STOPS[i - 1];
    var right = HEAT_STOPS[i];
    if (clamped <= right.at) {
      var ratio = (clamped - left.at) / (right.at - left.at);
      return [
        Math.round(left.rgb[0] + (right.rgb[0] - left.rgb[0]) * ratio),
        Math.round(left.rgb[1] + (right.rgb[1] - left.rgb[1]) * ratio),
        Math.round(left.rgb[2] + (right.rgb[2] - left.rgb[2]) * ratio),
      ];
    }
  }
  return HEAT_STOPS[HEAT_STOPS.length - 1].rgb.slice();
}

function heatColor(t) {
  return "rgb(" + heatRgb(t).join(",") + ")";
}

function heatTint(t) {
  return "rgba(" + heatRgb(t).join(",") + ",0.14)";
}

function createRow(node, depth, isRoot) {
  var isDir = node.kind === "dir";
  var row = document.createElement("div");
  row.className = "heat-row " + (isDir ? "heat-row-dir" : "heat-row-file") + (isRoot ? " heat-row-root" : "");
  row.setAttribute("data-path", node.path);
  row.setAttribute("data-depth", String(depth));
  row.setAttribute("data-kind", node.kind);
  row.style.paddingLeft = (depth * 16 + (isDir ? 8 : 4)) + "px";

  var value = isDir ? node.total : node.count;
  var total = currentData && currentData.root ? currentData.root.total : 0;
  var t = heatScale(value, total);
  var color = heatColor(t);
  var unread = value === 0;
  if (unread) row.classList.add("heat-row-unread");
  if (isDir) {
    row.style.setProperty("--heat-tint", unread ? "rgba(148,154,173,0.10)" : heatTint(t));
    row.title = node.path + " — " + value + " reads";
  } else {
    row.style.borderLeft = "4px solid " + (unread ? UNREAD_COLOR : color);
    row.title = node.path + " — " + value + " reads (" + formatShare(value, total) + " of tree reads)";
  }

  var chevron = document.createElement("span");
  chevron.className = "heat-chevron";
  chevron.textContent = isDir ? "▸" : "";
  row.appendChild(chevron);

  var icon = document.createElement("span");
  icon.className = "heat-icon";
  icon.textContent = isDir ? "📁" : "📄";
  row.appendChild(icon);

  var name = document.createElement("span");
  name.className = "heat-name";
  name.textContent = isRoot ? node.name + "  (" + node.path + ")" : node.name;
  row.appendChild(name);

  var bar = document.createElement("span");
  bar.className = "heat-bar";
  var fill = document.createElement("span");
  fill.className = "heat-bar-fill";
  fill.style.width = (value > 0 && total > 0 ? Math.max(2, Math.min(100, value / total * 100)) : 0) + "%";
  fill.style.background = unread ? UNREAD_COLOR : color;
  bar.appendChild(fill);
  row.appendChild(bar);

  var count = document.createElement("span");
  count.className = "heat-count";
  count.textContent = formatNumber(value);
  row.appendChild(count);

  return row;
}

function renderChildren(parent, container, depth) {
  parent.children.forEach(function(node) {
    var row = createRow(node, depth, false);
    container.appendChild(row);
    if (node.kind !== "dir") return;
    var group = document.createElement("div");
    group.className = "heat-children";
    group.style.display = "none";
    container.appendChild(group);
  });
}

function renderTree(data) {
  var container = document.getElementById("heat-tree");
  container.innerHTML = "";
  expanded = new Set();
  if (!data.root || data.root.children.length === 0) {
    var empty = document.createElement("div");
    empty.className = "empty-state";
    empty.textContent = "No files or Read calls for this cwd and window.";
    container.appendChild(empty);
    return;
  }
  var rootRow = createRow(data.root, 0, true);
  rootRow.classList.add("expanded");
  expanded.add(data.root.path);
  container.appendChild(rootRow);
  var rootGroup = document.createElement("div");
  rootGroup.className = "heat-children";
  rootGroup.setAttribute("data-rendered", "1");
  container.appendChild(rootGroup);
  renderChildren(data.root, rootGroup, 1);
}

function unmarkSubtree(node) {
  expanded.delete(node.path);
  if (node.kind === "dir") node.children.forEach(unmarkSubtree);
}

function toggleDir(row) {
  var path = row.getAttribute("data-path");
  var node = nodeIndex.get(path);
  var group = row.nextElementSibling;
  if (!node || node.kind !== "dir" || !group || !group.classList.contains("heat-children")) return;
  var depth = Number(row.getAttribute("data-depth"));
  if (expanded.has(path)) {
    expanded.delete(path);
    unmarkSubtree(node);
    row.classList.remove("expanded");
    group.style.display = "none";
    group.innerHTML = "";
    group.removeAttribute("data-rendered");
  } else {
    expanded.add(path);
    row.classList.add("expanded");
    if (group.getAttribute("data-rendered") !== "1") {
      renderChildren(node, group, depth + 1);
      group.setAttribute("data-rendered", "1");
    }
    group.style.display = "";
  }
}

})();
