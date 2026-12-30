"use strict";
// The Over time charts, loaded after dashboard.html's main script (they are
// called only once data arrives).
// Chart markers: one colour per kind, numbered left to right, the same
// number on the tag above the charts, on every line and in the list below.
const MK = {owner: ["#BC8CFF", "your marker", "your markers"], setting: ["#F0B44C", "setting change", "setting changes"],
  delegate: ["#39C5CF", "delegation", "delegations"], breaker: ["#F47067", "breaker", "breaker opened or closed"]};
const mkOf = m => MK[m.kind] || (m.auto ? MK.setting : MK.owner);
// A value with its unit: a share of each bucket shows as a percentage.
const withUnit = (v, unit) => v == null ? "-" : unit === "share" ? Math.round(v * 100) + "%" : (Math.round(v * 10) / 10) + (unit === "%" ? "%" : unit ? " " + unit : "");
// The top of a chart's scale: the next 1, 2 or 5 times a power of ten.
function niceMax(v) {
  if (v <= 1) return 1;
  const p = Math.pow(10, Math.floor(Math.log10(v)));
  return [1, 2, 5, 10].map(k => k * p).find(m => m >= v);
}
// Bucket i covers edges[i] to edges[i + 1]; an answer without edges is cut
// into even buckets.
const edgesOf = (ch, n) => ch.edges_ms && ch.edges_ms.length === n + 1 ? ch.edges_ms
  : Array.from({length: n + 1}, (_, i) => ch.from_ms + i * (ch.to_ms - ch.from_ms) / n);
const dayOf = (ms, utc) => new Date(ms).toLocaleDateString(undefined, Object.assign({day: "numeric", month: "short"}, new Date(ms).getFullYear() === new Date().getFullYear() ? {} : {year: "numeric"}, utc ? {timeZone: "UTC"} : {}));
// A clock time with its zone, so the repeated hour of a clock change reads apart.
const clock = ms => new Date(ms).toLocaleString(undefined, {day: "numeric", month: "short", hour: "2-digit", minute: "2-digit", hourCycle: "h23", timeZoneName: "short"});
// What one bucket covers: a UTC day, or a span of clock time; a partial
// bucket at either end of the window says so.
function spanText(a, b, ch, i, n) {
  const part = ch.step_ms && b - a < ch.step_ms;
  if (ch.utc_days && ch.step_ms > 864e5) return dayOf(a, true) + " to " + dayOf(b - 1, true) + " (UTC)";
  if (ch.utc_days) return dayOf(a, true) + " (UTC)" + (part ? (i === n - 1 ? ", until " + hhmm(b) : ", from " + hhmm(a)) : "");
  return clock(a) + " to " + hhmm(b) + (part && i === n - 1 ? " (so far)" : "");
}
function spark(name, note, vals, color, cap, ch, unit) {
  const n = vals.length, e = edgesOf(ch, n), timed = ch.to_ms - ch.from_ms > 1;
  const tip = i => (timed ? spanText(e[i], e[i + 1], ch, i, n) : "point " + (i + 1)) + ": " + (vals[i] == null ? "not measured" : withUnit(vals[i], unit));
  const all = `<details class="sub" style="font-size:11px"><summary>values</summary>${vals.map((v, i) => `<div class="mono">${esc(tip(i))}</div>`).join("")}</details>`;
  // One or two buckets draw a single step that says nothing: their values
  // are written out instead.
  if (n <= 2 && timed) {
    return `<div style="display:grid;grid-template-columns:168px minmax(0,1fr);gap:12px;align-items:center">
<div style="font-size:13px;font-weight:600">${esc(name)}</div><div class="mono" style="display:flex;gap:18px;flex-wrap:wrap">${vals.map((v, i) => `<span>${esc(tip(i))}</span>`).join("")}</div></div>`;
  }
  const got = vals.filter(v => v != null), h = 64, span = (e[n] - e[0]) || 1;
  const max = unit === "share" ? 1 : niceMax(Math.max(1, cap || 0, ...got));
  const X = ms => ((ms - e[0]) / span * 1000).toFixed(1), Y = v => Math.round(h - 3 - v / max * (h - 10));
  // A line over the measured buckets; a bucket not measured is a gap.
  let d = "", fill = "", pen = false;
  vals.forEach((v, i) => {
    if (v == null) { pen = false; return; }
    const x1 = X(e[i]), x2 = X(e[i + 1]), y = Y(v);
    d += pen ? ` V${y} H${x2}` : ` M${x1} ${y} H${x2}`;
    fill += ` M${x1} ${h} V${y} H${x2} V${h} Z`;
    pen = true;
  });
  const capY = cap ? Y(cap) : -10;
  const xs = ms => Math.round((ms - e[0]) / span * 1000);
  // One see-through bar per bucket: hovering says when and how much; a tap
  // or click writes the same under the chart's name (touch has no hover).
  const bars = vals.map((v, i) => `<rect data-tip="${esc(tip(i))}" x="${X(e[i])}" y="0" width="${(X(e[i + 1]) - X(e[i])).toFixed(1)}" height="${h}" fill="#000" fill-opacity="0"><title>${esc(tip(i))}</title></rect>`).join("");
  const ms = ch.markers || [];
  // Marker spans sit under the bars so they do not take the bars' hover.
  const spans = ms.filter(m => m.until_ms).map(m => {
    const x = xs(m.at_ms), x2 = Math.min(1000, xs(m.until_ms));
    return x2 > 0 ? `<rect data-mk="${m.n}" x="${Math.max(0, x)}" y="0" width="${Math.max(2, x2 - Math.max(0, x))}" height="${h}" fill="rgba(188,140,255,0.16)"/>` : "";
  }).join("");
  const lines = ms.filter(m => !m.until_ms).map(m => {
    const x = xs(m.at_ms), c = mkOf(m)[0], t = `<title>${esc((m.n ? "#" + m.n + " " : "") + hhmm(m.at_ms) + " " + mkOf(m)[1] + ": " + m.name)}</title>`;
    // A wide see-through line under the thin one makes the marker easy to hover.
    return x >= 0 && x <= 1000 ? `<g class="mk" data-mk="${m.n}">${t}<line x1="${x}" x2="${x}" y1="0" y2="${h}" stroke="#000" stroke-opacity="0" stroke-width="14" vector-effect="non-scaling-stroke"/><line class="mkl" x1="${x}" x2="${x}" y1="0" y2="${h}" stroke="${c}" stroke-width="2" vector-effect="non-scaling-stroke"/></g>` : "";
  }).join("");
  // The scale: its top and zero, on the chart's left edge.
  const tick = (txt, pos) => `<span class="mono" style="position:absolute;left:4px;${pos};font-size:10px;line-height:12px;color:#9AA6B2;background:rgba(17,22,29,.75);padding:0 3px;border-radius:3px;pointer-events:none">${esc(txt)}</span>`;
  const last = [...vals].reverse().find(v => v != null), now = last == null ? "not measured" : withUnit(last, unit);
  return `<div class="spark" style="display:grid;grid-template-columns:168px minmax(0,1fr);gap:12px;align-items:center">
<div><div style="font-size:13px;font-weight:600">${esc(name)}</div><div class="sub" data-readout>${esc(note ? note + "; " : "")}latest ${esc(now)}</div>${all}</div>
<div style="position:relative"><svg viewBox="0 0 1000 ${h}" preserveAspectRatio="none" style="width:100%;height:${h}px;display:block;background:#11161D;border-radius:6px" role="img" aria-label="${esc(name + ", latest " + now + ", scale 0 to " + withUnit(max, unit))}">
<line x1="0" x2="1000" y1="${capY}" y2="${capY}" stroke="#6E7681" stroke-dasharray="4 4" vector-effect="non-scaling-stroke"/>${spans}
<path d="${fill}" fill="${color}" fill-opacity=".18"/><path d="${d}" fill="none" stroke="${color}" stroke-width="2" vector-effect="non-scaling-stroke"/>${bars}${lines}</svg>${tick(withUnit(max, unit), "top:2px")}${tick(withUnit(0, unit), "bottom:2px")}</div></div>`;
}
// A tap or click on a bucket shows its time and value under the chart's name.
document.addEventListener("click", e => {
  const b = e.target.closest && e.target.closest("[data-tip]"), box = b && b.closest(".spark"), out = box && box.querySelector("[data-readout]");
  if (out) out.textContent = b.dataset.tip;
});
function axis(ch) {
  const span = ch.to_ms - ch.from_ms, fmt = ms => span > 2 * 864e5 ? dayOf(ms, ch.utc_days) : hhmm(ms);
  return `<div style="display:grid;grid-template-columns:168px minmax(0,1fr);gap:12px"><span></span><div class="sub mono" style="display:flex;justify-content:space-between;font-size:11px">
${[0, 1, 2, 3, 4, 5].map(i => `<span>${fmt(ch.from_ms + i * span / 6)}</span>`).join("")}<span>now ${hhmm(ch.to_ms)}</span></div></div>`;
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
  return markerTags(ms, ch) + ch.series.map(s => spark(s.label || NAMES[s.name] || s.name, s.name === "builders" ? "dashed line: cap " + ch.cap : s.unit === "share" ? "share of each bucket" : "", s.values, COLORS[s.name] || C.blue, s.name === "builders" ? ch.cap : 0, c2, s.unit)).join("") + axis(ch) + (ch.markers ? markerList(ms) : "");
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
// ---- Measures, week by week (labels and points on the same scale) ----
const day = ms => new Date(ms).toLocaleDateString(undefined, {day: "numeric", month: "short", timeZone: "UTC"});
function weekChart(s, d) {
  const W = 600, H = 150, L = 40, Rr = 12, T = 12, B = 26, n = d.weeks.length;
  // Each week is a slot; its point sits mid-week, a marker where it fell.
  const x = i => L + (i + 0.5) * (W - L - Rr) / n;
  const xt = ms => L + (ms - d.weeks[0]) / (n * 6048e5) * (W - L - Rr);
  const base = s.baseline.map(b => ({i: d.weeks.indexOf(b.week_ms), v: b.value})).filter(b => b.i >= 0);
  const vals = s.points.filter(v => v != null).concat(base.map(b => b.v)), max = niceMax(Math.max(1, ...vals));
  const y = v => T + (H - T - B) * (1 - v / max);
  let path = "", pen = false;
  s.points.forEach((v, i) => { if (v == null) { pen = false; return; } path += (pen ? " L" : " M") + x(i).toFixed(1) + " " + y(v).toFixed(1); pen = true; });
  const marks = d.markers.map(m => { const mx = xt(m.at_ms); return mx >= L && mx <= W - Rr ? `<line x1="${mx}" x2="${mx}" y1="${T}" y2="${H - B}" stroke="#BC8CFF" stroke-width="1.5" stroke-dasharray="3 3"><title>${esc(day(m.at_ms) + " " + m.name)}</title></line><text x="${mx + 3}" y="${T + 9}" font-size="10" fill="#BC8CFF">${esc(m.name)}</text>` : ""; }).join("");
  const unit = v => (s.unit === "$" ? "$" : "") + v + (s.unit && s.unit !== "$" ? (s.unit === "%" ? "%" : " " + s.unit) : "");
  const nm = s.points.map((v, i) => v == null && !base.some(b => b.i === i) ? `<text x="${x(i)}" y="${H - B - 4}" font-size="9" fill="#6E7681" text-anchor="middle">n/m</text>` : "").join("");
  const last = [...s.points].reverse().find(v => v != null), before = base.length ? base[base.length - 1].v : null;
  return `<div class="card"><div style="display:flex;justify-content:space-between;gap:8px;flex-wrap:wrap"><span style="font-weight:600;font-size:13px">${esc(s.label)}</span>
<span class="sub">${last != null ? "latest <strong style=\"color:#E6EDF3\">" + esc(unit(last)) + "</strong>" : ""}${before != null ? " · before aiq " + esc(unit(before)) : ""} · ${esc(s.better)} is better</span></div>
${s.note && !base.length ? `<div class="sub" style="padding:22px 0;text-align:center">${esc(s.note)}</div>` : `<svg viewBox="0 0 ${W} ${H}" style="width:100%;height:auto;display:block;margin-top:6px" role="img" aria-label="${esc(s.label + ", weekly")}">
<line x1="${L}" x2="${W - Rr}" y1="${H - B}" y2="${H - B}" stroke="#2A313C"/><text x="${L + 4}" y="${T + 8}" font-size="10" fill="#9AA6B2">${esc(unit(max))}</text><text x="${L + 4}" y="${H - B - 3}" font-size="10" fill="#9AA6B2">${esc(unit(0))}</text>
${d.weeks.map((w, i) => i % Math.ceil(n / 8) ? "" : `<text x="${x(i)}" y="${H - 8}" font-size="10" fill="#9AA6B2" text-anchor="middle">${esc(day(w))}</text>`).join("")}${marks}${nm}
${base.map(b => `<rect x="${x(b.i) - 5}" y="${y(b.v) - 5}" width="10" height="10" fill="none" stroke="#9AA6B2" stroke-width="2"><title>before aiq, week of ${esc(day(d.weeks[b.i]))}: ${esc(unit(b.v))}</title></rect>`).join("")}
<path d="${path}" fill="none" stroke="#58A6FF" stroke-width="2"/>${s.points.map((v, i) => v == null ? "" : `<circle cx="${x(i)}" cy="${y(v)}" r="3.5" fill="#58A6FF"><title>week of ${esc(day(d.weeks[i]))}: ${esc(unit(v))}</title></circle>`).join("")}</svg>`}</div>`;
}
