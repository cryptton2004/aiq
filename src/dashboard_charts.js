"use strict";
// The Over time charts, loaded after dashboard.html's main script (they are
// called only once data arrives).
// Chart markers: one colour per kind, numbered left to right, the same
// number on the tag above the charts, on every line and in the list below.
const MK = {owner: ["#BC8CFF", "your marker", "your markers"], setting: ["#F0B44C", "setting change", "setting changes"],
  delegate: ["#39C5CF", "delegation", "delegations"], breaker: ["#F47067", "breaker", "breaker opened or closed"]};
const mkOf = m => MK[m.kind] || (m.auto ? MK.setting : MK.owner);
// A value with its unit: a share of each bucket shows as a percentage.
const withUnit = (v, unit) => v == null ? "-" : unit === "share" ? Math.round(v * 100) + "%" : (Math.round(v * 10) / 10) + (unit ? " " + unit : "");
// The top of a chart's scale: the next 1, 2 or 5 times a power of ten.
function niceMax(v) {
  if (v <= 1) return 1;
  const p = Math.pow(10, Math.floor(Math.log10(v)));
  return [1, 2, 5, 10].map(k => k * p).find(m => m >= v);
}
function spark(name, note, vals, color, cap, ch, unit) {
  // One or two buckets draw a single step that says nothing: their values
  // are written out instead.
  if (vals.length <= 2 && ch.to_ms - ch.from_ms > 1) {
    const step = (ch.to_ms - ch.from_ms) / vals.length;
    const at = ms => step >= 864e5 ? new Date(ms).toLocaleDateString(undefined, {day: "numeric", month: "short"}) : when(ms);
    return `<div style="display:grid;grid-template-columns:168px minmax(0,1fr);gap:12px;align-items:center">
<div style="font-size:13px;font-weight:600">${esc(name)}</div><div class="mono" style="display:flex;gap:18px;flex-wrap:wrap">${vals.map((v, i) => `<span><span class="sub">${esc(at(ch.from_ms + i * step))}</span> ${esc(withUnit(v, unit))}</span>`).join("")}</div></div>`;
  }
  const n = vals.length, max = unit === "share" ? 1 : niceMax(Math.max(1, cap || 0, ...vals)), h = 64, span = ch.to_ms - ch.from_ms;
  let d = "";
  vals.forEach((v, i) => { const x = Math.round(i * 1000 / n), y = Math.round(h - 3 - v / max * (h - 10)); d += i ? ` H${x} V${y}` : `M0 ${y}`; });
  d += " H1000";
  const capY = cap ? Math.round(h - 3 - cap / max * (h - 10)) : -10;
  const xs = ms => Math.round((ms - ch.from_ms) / span * 1000);
  // One see-through bar per bucket: hovering it says when and how much.
  const step = span / n, timed = span > 1;
  const at = ms => span > 2 * 864e5 && step >= 864e5 ? new Date(ms).toLocaleDateString(undefined, {day: "numeric", month: "short"}) : when(ms);
  const bars = vals.map((v, i) => `<rect x="${i * 1000 / n}" y="0" width="${1000 / n}" height="64" fill="#000" fill-opacity="0"><title>${esc((timed ? at(ch.from_ms + i * step) + (step < 864e5 ? " to " + hhmm(ch.from_ms + (i + 1) * step) : "") : "point " + (i + 1)) + ": " + withUnit(v, unit))}</title></rect>`).join("");
  const marks = (ch.markers || []).map(m => {
    const x = xs(m.at_ms), c = mkOf(m)[0], tip = `<title>${esc((m.n ? "#" + m.n + " " : "") + hhmm(m.at_ms) + " " + mkOf(m)[1] + ": " + m.name)}</title>`;
    if (m.until_ms) { const x2 = Math.min(1000, xs(m.until_ms)); return x2 > 0 ? `<rect data-mk="${m.n}" x="${Math.max(0, x)}" y="0" width="${Math.max(2, x2 - Math.max(0, x))}" height="64" fill="rgba(188,140,255,0.16)">${tip}</rect>` : ""; }
    // A wide see-through line under the thin one makes the marker easy to hover.
    return x >= 0 && x <= 1000 ? `<g class="mk" data-mk="${m.n}">${tip}<line x1="${x}" x2="${x}" y1="0" y2="64" stroke="#000" stroke-opacity="0" stroke-width="14" vector-effect="non-scaling-stroke"/><line class="mkl" x1="${x}" x2="${x}" y1="0" y2="64" stroke="${c}" stroke-width="2" vector-effect="non-scaling-stroke"/></g>` : "";
  }).join("");
  // The scale: its top and zero, on the chart's left edge.
  const tick = (txt, pos) => `<span class="mono" style="position:absolute;left:4px;${pos};font-size:10px;line-height:12px;color:#9AA6B2;background:rgba(17,22,29,.75);padding:0 3px;border-radius:3px;pointer-events:none">${esc(txt)}</span>`;
  const now = n ? withUnit(vals[n - 1], unit) : "-";
  return `<div style="display:grid;grid-template-columns:168px minmax(0,1fr);gap:12px;align-items:center">
<div><div style="font-size:13px;font-weight:600">${esc(name)}</div><div class="sub">${esc(note ? note + "; " : "")}latest ${esc(now)}</div></div>
<div style="position:relative"><svg viewBox="0 0 1000 64" preserveAspectRatio="none" style="width:100%;height:64px;display:block;background:#11161D;border-radius:6px" role="img" aria-label="${esc(name + ", latest " + now + ", scale 0 to " + withUnit(max, unit))}">
<line x1="0" x2="1000" y1="${capY}" y2="${capY}" stroke="#6E7681" stroke-dasharray="4 4" vector-effect="non-scaling-stroke"/>
<path d="${d} V64 H0 Z" fill="${color}" fill-opacity=".18"/><path d="${d}" fill="none" stroke="${color}" stroke-width="2" vector-effect="non-scaling-stroke"/>${bars}${marks}</svg>${tick(withUnit(max, unit), "top:2px")}${tick(withUnit(0, unit), "bottom:2px")}</div></div>`;
}
function axis(ch) {
  const span = ch.to_ms - ch.from_ms, fmt = ms => span > 2 * 864e5 ? new Date(ms).toLocaleDateString(undefined, {day: "numeric", month: "short"}) : hhmm(ms);
  return `<div style="display:grid;grid-template-columns:168px minmax(0,1fr);gap:12px"><span></span><div class="sub mono" style="display:flex;justify-content:space-between;font-size:11px">
${[0, 1, 2, 3, 4, 5].map(i => `<span>${fmt(ch.from_ms + i * span / 6)}</span>`).join("")}<span>now ${hhmm(Date.now())}</span></div></div>`;
}
// The markers inside the window, numbered oldest first.
function inWindow(ch) {
  return (ch.markers || []).filter(m => (m.until_ms || m.at_ms) >= ch.from_ms && m.at_ms <= ch.to_ms)
    .sort((a, b) => a.at_ms - b.at_ms).map((m, i) => Object.assign({}, m, {n: i + 1}));
}
const mkBadge = (m, extra) => `<span data-mk="${m.n}" title="${esc("#" + m.n + " " + when(m.at_ms) + " " + mkOf(m)[1] + ": " + m.name)}" style="display:inline-block;min-width:18px;padding:0 4px;border-radius:4px;background:${mkOf(m)[0]};color:#0D1117;font:700 10px/16px ui-monospace,monospace;text-align:center;cursor:default;${extra || ""}">${m.n}</span>`;
// Numbered tags above the charts, staggered over up to three rows so close
// markers stay readable.
function markerTags(ms, ch) {
  if (!ms.length) return "";
  const span = ch.to_ms - ch.from_ms, last = [-99, -99, -99];
  const tags = ms.map(m => {
    const x = Math.max(0, Math.min(1000, Math.round((m.at_ms - ch.from_ms) / span * 1000)));
    let lane = last.findIndex(l => x - l >= 26);
    if (lane < 0) lane = last.indexOf(Math.min(...last));
    last[lane] = x;
    const shift = x < 15 ? "0" : x > 985 ? "-100%" : "-50%";
    return mkBadge(m, `position:absolute;left:${x / 10}%;top:${lane * 19}px;transform:translateX(${shift})`);
  });
  const rows = last.filter(l => l > -99).length;
  return `<div style="display:grid;grid-template-columns:168px minmax(0,1fr);gap:12px;align-items:end"><div class="sub">markers</div>
<div style="position:relative;height:${rows * 19}px">${tags.join("")}</div></div>`;
}
// The legend and every marker in the window, newest first.
function markerList(ms) {
  const legend = `<div class="sub" style="display:flex;gap:6px 18px;flex-wrap:wrap">${Object.values(MK).map(k => `<span><span style="display:inline-block;width:3px;height:12px;background:${k[0]};margin-right:6px;vertical-align:-2px"></span>${k[2]}</span>`).join("")}</div>`;
  if (!ms.length) return `<div style="margin-top:8px">${legend}<div class="sub" style="margin-top:6px">No markers in this window.</div></div>`;
  const rows = ms.slice().reverse().map(m => `<div data-mk="${m.n}" style="display:grid;grid-template-columns:34px 170px 130px minmax(0,1fr);gap:8px;align-items:center;padding:3px 0;border-bottom:1px solid #222934;font-size:12px">
${mkBadge(m)}<span class="mono sub">${esc(when(m.at_ms))}${m.until_ms ? " to " + esc(hhmm(m.until_ms)) : ""}</span><span style="color:${mkOf(m)[0]}">${esc(mkOf(m)[1])}</span><span style="color:#C9D1D9;overflow-wrap:anywhere">${esc(m.name)}</span></div>`).join("");
  return `<div style="margin-top:10px">${legend}<div class="sub" style="margin:10px 0 4px">${ms.length} marker(s) in this window, newest first</div>
<div style="max-height:200px;overflow-y:auto">${rows}</div></div>`;
}
function charts(ch) {
  const ms = inWindow(ch), c2 = Object.assign({}, ch, {markers: ms});
  return markerTags(ms, ch) + ch.series.map(s => spark(NAMES[s.name] || s.name, s.name === "builders" ? "dashed line: cap " + ch.cap : s.unit === "share" ? "share of each bucket" : "", s.values, COLORS[s.name] || C.blue, s.name === "builders" ? ch.cap : 0, c2, s.unit)).join("") + axis(ch) + (ch.markers ? markerList(ms) : "");
}
// Hovering a marker's tag, line or list row lights up the same marker everywhere.
const markHot = (e, on) => {
  const el = e.target.closest && e.target.closest("[data-mk]");
  if (!el || !el.dataset.mk || el.dataset.mk === "undefined") return;
  const box = el.closest("section") || document;
  box.querySelectorAll(`[data-mk="${el.dataset.mk}"]`).forEach(x => x.classList.toggle("hot", on));
};
document.addEventListener("mouseover", e => markHot(e, true));
document.addEventListener("mouseout", e => markHot(e, false));
