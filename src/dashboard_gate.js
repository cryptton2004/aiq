// The Gate page's steps: one run as a flow and a timeline, which step got
// slower, and the cost per day. Step names come from the gate's output and
// are always escaped.
const G = {hot: "#d95926", hotFill: "#5c2a14", box: "#222934", line: "#4A5565", bar: "#3A4350", wait: "#8b7bd8", lines: ["#d95926", "#3987e5", "#199e70"]};
const mmss = s => { s = Math.round(s); const h = Math.floor(s / 3600), m = Math.floor(s / 60) % 60; return (h ? h + ":" + String(m).padStart(2, "0") : m) + ":" + String(s % 60).padStart(2, "0"); };
const swatch = (c, t) => `<span style="white-space:nowrap"><span style="display:inline-block;width:12px;height:12px;border-radius:3px;background:${c};margin-right:6px;vertical-align:-1px"></span>${esc(t)}</span>`;
const legend = parts => `<div class="sub" style="display:flex;flex-wrap:wrap;gap:4px 18px;margin:12px 0">${parts.join("")}</div>`;
const issuesOf = m => (m || []).join(", ") || "main alone";
let gateRun = null, gateData = null;

// The run's steps with their ends, and the chain back from the last one to
// finish. No chain when a step was cut short: the last end is not known.
function gateChain(r) {
  const wall = r.gate_seconds, by = {};
  const all = r.steps.map(s => Object.assign({end: s.start + s.seconds}, s))
    .concat((r.steps_open || []).map(s => Object.assign({}, s, {end: Math.max(wall, s.start), seconds: Math.max(0, wall - s.start), open: true})));
  all.forEach(s => by[s.name] = s);
  const chain = new Set();
  if (!(r.steps_open || []).length) for (let s = by[r.steps[r.steps.length - 1].name]; s && !chain.has(s.name); s = by[s.after]) chain.add(s.name);
  return {all, by, chain, wall};
}
const stepTip = s => s.name + ": " + (s.open ? "cut short, " + mmss(s.start) + " to the end" : mmss(s.seconds) + ", from " + mmss(s.start) + " to " + mmss(s.end) + (s.ok ? "" : ", failed")) + (s.after ? "; started after " + s.after + " ended" : "");

// Boxes left to right: a box hangs from the shown step that ended last
// before it started; one row per branch.
function gateFlow(g, shown) {
  const seen = s => { let p = g.by[s.after]; while (p && !shown.includes(p)) p = g.by[p.after]; return p || null; };
  const kids = p => shown.filter(s => seen(s) === p);
  const pos = {}; let row = 0, deep = 0;
  const walk = (s, d) => {
    deep = Math.max(deep, d);
    const top = row, k = kids(s);
    k.forEach(x => walk(x, d + 1));
    if (!k.length) row++;
    pos[s.name] = [d, top];
  };
  kids(null).forEach(s => walk(s, 1));
  const W = 132, GAP = 24, H = 52, R = 60, X = d => 4 + d * (W + GAP), Y = r => 4 + r * R, end = deep + 1;
  let grey = "", hot = "", boxes = "";
  const edge = (x1, y1, x2, y2, on, mx) => {
    const p = `<path d="M${x1} ${y1} H${mx} V${y2} H${x2 - 2}" fill="none" stroke="${on ? G.hot : G.line}" stroke-width="${on ? 3 : 1.5}" marker-end="url(#${on ? "gh" : "gg"})"/>`;
    if (on) hot += p; else grey += p;
  };
  const box = (x, y, name, time, on, tip, bad) => {
    let t = [name];
    if (name.length > 17) {
      let i = Math.max(name.lastIndexOf(".", 17), name.lastIndexOf(" ", 17));
      if (i < 1) i = 16;
      t = [name.slice(0, i + 1), name.slice(i + 1)].map(l => l.length > 18 ? l.slice(0, 17) + "…" : l);
    }
    boxes += `<g><title>${esc(tip)}</title><rect x="${x}" y="${y}" width="${W}" height="${H}" rx="7" fill="${on ? G.hotFill : G.box}" stroke="${bad ? C.bad : on ? G.hot : G.line}"/>${t.map((l, i) => `<text x="${x + W / 2}" y="${y + (t.length > 1 ? 15 : 21) + i * 15}" fill="#E6EDF3" font-size="12.5" font-weight="600" text-anchor="middle">${esc(l)}</text>`).join("")}<text x="${x + W / 2}" y="${y + (t.length > 1 ? 46 : 39)}" fill="#C9D1D9" font-size="12.5" text-anchor="middle">${esc(time)}</text></g>`;
  };
  const lit = g.chain.size > 0;
  box(X(0), Y(0), "Gate starts", "0:00", lit, "Gate starts");
  box(X(end), Y(0), "Verdict", mmss(g.wall), lit, "Verdict after " + mmss(g.wall));
  shown.forEach(s => {
    const [d, r] = pos[s.name], p = seen(s), on = g.chain.has(s.name), [pd, pr] = p ? pos[p.name] : [0, 0];
    edge(X(pd) + W, Y(pr) + H / 2, X(d), Y(r) + H / 2, on, X(d) - GAP / 2);
    if (!kids(s).length) edge(X(d) + W, Y(r) + H / 2, X(end), Y(0) + H / 2 + (on ? 0 : 8), on, X(end) - GAP / 2);
    box(X(d), Y(r), s.name, s.open ? "cut short" : mmss(s.seconds), on, stepTip(s), !s.open && !s.ok);
  });
  const w = X(end) + W + 4, h = Y(row) + 4, mark = (id, c) => `<marker id="${id}" markerUnits="userSpaceOnUse" markerWidth="9" markerHeight="9" refX="7" refY="4.5" orient="auto"><path d="M0 0L9 4.5L0 9Z" fill="${c}"/></marker>`;
  return `<div style="overflow-x:auto"><svg viewBox="0 0 ${w} ${h}" style="display:block;width:100%;max-width:${w}px;min-width:${Math.round(w * 0.8)}px" role="img" aria-label="${esc("Flow of the gate's steps" + (lit ? "; the last chain to finish: " + [...g.chain].reverse().join(", then ") : ""))}"><defs>${mark("gh", G.hot)}${mark("gg", G.line)}</defs>${grey}${hot}${boxes}</svg></div>`;
}

function gateTimeline(g, shown, budget) {
  const unit = [60, 300, 600, 1800, 3600].find(u => g.wall / u <= 8) || 7200, max = Math.max(1, Math.ceil(Math.max(g.wall, budget || 0) / unit)) * unit;
  const pc = s => Math.min(100, s / max * 100);
  const limit = budget ? `<span style="position:absolute;top:0;bottom:0;left:min(${pc(budget)}%, calc(100% - 2px));border-left:2px dashed #C9D1D9"></span>` : "";
  const lane = (name, s, e, on, tip, bad, label) => {
    const wide = pc(e) - pc(s) >= 9;
    return `<div class="ell" title="${esc(name)}" style="text-align:right;line-height:22px">${esc(name)}</div>
<div title="${esc(tip)}" style="position:relative;height:22px;background:linear-gradient(90deg,#222934 1px,transparent 1px) 0 0/${unit / max * 100}% 100%"><span style="position:absolute;top:2px;bottom:2px;left:${pc(s)}%;width:${Math.max(0.2, pc(e) - pc(s))}%;border-radius:4px;background:${on ? G.hot : G.bar};${bad ? "outline:1px solid " + C.bad : ""}"></span>${limit}<span style="position:absolute;line-height:22px;white-space:nowrap;color:#E6EDF3;left:${wide ? pc(s) + 0.8 : pc(e) + 0.6}%">${esc(label)}</span></div>`;
  };
  const order = shown.slice().sort((a, b) => g.chain.has(b.name) - g.chain.has(a.name) || (g.chain.has(a.name) ? a.start - b.start : b.end - a.end));
  const ticks = Array.from({length: max / unit + 1}, (_, i) => `<span style="position:absolute;left:${i * unit / max * 100}%;transform:translateX(${i * unit === max ? "-100%" : i ? "-50%" : "0"})">${i * unit / 60}</span>`).join("");
  return `<div style="overflow-x:auto;margin-top:16px"><div style="display:grid;grid-template-columns:190px minmax(0,1fr);gap:4px 12px;font-size:13px;min-width:620px;color:#C9D1D9">
<div class="sub" style="text-align:right">minutes</div><div class="sub" style="position:relative;height:18px">${ticks}</div>
${lane("Whole gate", 0, g.wall, g.chain.size > 0, "Whole gate " + mmss(g.wall), false, mmss(g.wall))}
${order.map(s => lane(s.name, s.start, s.end, g.chain.has(s.name), stepTip(s), !s.open && !s.ok, s.open ? "cut short" : mmss(s.seconds) + (s.ok ? "" : " failed"))).join("")}</div></div>`;
}

function gateOne(d) {
  const run = d.runs.find(r => r.at_ms === gateRun) || d.runs[0], budget = d.budget_minutes ? d.budget_minutes * 60 : 0;
  const g = gateChain(run), last = g.by[run.steps[run.steps.length - 1].name], more = run.seconds - run.gate_seconds;
  const pick = `<select id="gate-run" aria-label="Gate run" style="font:inherit;font-size:13px;min-height:38px;max-width:100%;background:#11161D;color:#E6EDF3;border:1px solid #3A4350;border-radius:8px;padding:6px 10px">${d.runs.map(r => `<option value="${r.at_ms}"${r === run ? " selected" : ""}>${esc(when(r.at_ms) + ", " + r.result + ", " + mmss(r.gate_seconds) + ": " + issuesOf(r.members))}</option>`).join("")}</select>`;
  const tile = (l, v, n) => `<div class="card"><div class="sub">${esc(l)}</div><div style="font-size:20px;font-weight:700">${esc(v)}</div><div class="sub ell" title="${esc(n)}">${esc(n)}</div></div>`;
  const others = g.all.filter(s => !g.chain.has(s.name)), next = g.chain.size && others.length ? others.reduce((a, b) => b.end > a.end ? b : a) : null;
  const tiles = `<div class="grid" style="grid-template-columns:repeat(auto-fit,minmax(150px,1fr));margin-top:12px">${tile("Gate", mmss(run.gate_seconds), more > 0 ? mmss(more) + " more for a rerun or the holdout" : run.machine ? "on " + run.machine : run.result)}
${tile("Waited before it", run.waited_ms == null ? "-" : mmss(run.waited_ms / 1000), run.waited_ms == null ? "not recorded" : "for free memory")}
${budget && run.result === "green" ? tile(run.gate_seconds > budget ? "Over the budget" : "Left of the budget", mmss(Math.abs(run.gate_seconds - budget)), "budget " + mmss(budget)) : ""}
${next && run.steps_placed !== "none" ? tile("Next to finish", mmss(next.end), next.name) : ""}</div>`;
  const head = `<div class="ph"><h2>One gate run</h2>${pick}</div>`;
  const say = t => `<p style="margin:0;color:#C9D1D9;line-height:1.5">${esc(t)}</p>`;
  if (run.steps_placed === "none") {
    return head + say("This gate names a step twice, names too many, or leaves out a step's time, so its steps cannot be drawn. What it printed:") + tiles
      + `<div style="margin-top:12px;font-size:13px">${run.steps.slice().sort((a, b) => b.seconds - a.seconds).map(s => `<div class="line" style="grid-template-columns:minmax(0,1fr) auto"><span>${esc(s.name)}${s.ok ? "" : " (failed)"}</span><span class="mono">${mmss(s.seconds)}</span></div>`).join("")}</div>`;
  }
  const shown = g.all.filter(s => s.seconds >= Math.min(60, g.wall / 50) || g.chain.has(s.name) || s.open || !s.ok).sort((a, b) => g.chain.has(b.name) - g.chain.has(a.name) || a.start - b.start || b.seconds - a.seconds);
  const small = g.all.filter(s => !shown.includes(s));
  return head + say(g.chain.size ? `${last.name} finished last: it ran for ${mmss(last.seconds)} of the ${mmss(g.wall)}.${next ? ` Without that chain, the next to finish was ${next.name}, at ${mmss(next.end)}.` : ""}`
    : `This gate stopped with ${run.steps_open.length === 1 ? "1 step" : run.steps_open.length + " steps"} still running, so it has no last step.`) + tiles
    + legend([g.chain.size ? swatch(G.hot, "the last to finish, and what ended before it") : "", swatch(G.bar, g.chain.size ? "other steps" : "steps"), "<span>An arrow means \"started after that one ended\": it needed it, or waited for a free slot</span>"])
    + gateFlow(g, shown) + gateTimeline(g, shown, budget)
    + `<p class="sub" style="margin:10px 0 0">${run.steps_placed === "order" ? "aiq did not see this gate's lines as they came, so the starts are worked out from their order and the times the gate printed: they can be a few minutes off. " : ""}${budget ? "Dashed line: the " + mmss(budget) + " budget. " : ""}${small.length ? "Not drawn, too short: " + esc(small.map(s => s.name + " " + mmss(s.seconds)).join(", ")) + "." : ""}</p>`;
}

function gateTrend(d) {
  if (!d.runs.length) return "";
  const t = d.trend, title = "<h2>Which step got slower, and since when</h2>";
  if (!t.runs) return `<section class="panel" aria-label="Which step got slower"><div class="ph">${title}</div><p class="sub" style="margin:0;line-height:1.5">Nothing to compare yet: this needs ${t.need} green gates that ran every test, with no step cut short and no rerun. There are none in the last 14 days.</p></section>`;
  const lines = t.lines, pts = lines.flatMap(l => l.points), x0 = Math.min(...pts.map(p => p[0])), x1 = Math.max(...pts.map(p => p[0]));
  const top = niceMax(Math.max(1, ...pts.map(p => p[1] / 60))), X = m => 40 + (m - x0) / ((x1 - x0) || 1) * 948, Y = s => 214 - s / 60 / top * 190;
  const firsts = t.steps.filter(s => s.first && lines.some(l => l.step === s.step));
  const chart = x1 > x0 ? `${legend(lines.map((l, i) => swatch(G.lines[i], l.step)))}<div style="overflow-x:auto"><svg viewBox="0 0 1000 240" style="width:100%;min-width:560px;height:auto;display:block" role="img" aria-label="Minutes per step, the three longest">
${[0, 0.5, 1].map(f => `<line x1="40" x2="988" y1="${Y(top * 60 * f)}" y2="${Y(top * 60 * f)}" stroke="#222934"/><text x="34" y="${Y(top * 60 * f) + 4}" fill="#9AA6B2" font-size="12" text-anchor="end">${top * f}</text>`).join("")}
${[0, 0.25, 0.5, 0.75, 1].map(f => `<text x="${X(x0 + (x1 - x0) * f)}" y="234" fill="#9AA6B2" font-size="12" text-anchor="${f === 0 ? "start" : f === 1 ? "end" : "middle"}">${esc(when(x0 + (x1 - x0) * f))}</text>`).join("")}
${firsts.map(s => `<line x1="${X(s.first.at_ms)}" x2="${X(s.first.at_ms)}" y1="14" y2="214" stroke="#C9D1D9" stroke-dasharray="4 4"><title>${esc(s.step + " got slower: " + issuesOf(s.first.members))}</title></line>`).join("")}
${lines.map((l, i) => `<path d="${l.points.map((p, j) => (j ? "L" : "M") + X(p[0]).toFixed(1) + " " + Y(p[1]).toFixed(1)).join("")}" fill="none" stroke="${G.lines[i]}" stroke-width="2" stroke-linejoin="round"/>${l.points.map(p => `<circle cx="${X(p[0]).toFixed(1)}" cy="${Y(p[1]).toFixed(1)}" r="7" fill="${G.lines[i]}" fill-opacity="0"><title>${esc(l.step + " " + mmss(p[1]) + ", " + when(p[0]) + ", " + issuesOf(p[2]))}</title></circle>`).join("")}`).join("")}</svg></div>` : "";
  const th = (n, r) => `<th style="text-align:${r ? "right" : "left"};color:#9AA6B2;font-weight:600;padding:6px 8px;border-bottom:1px solid #2A313C">${n}</th>`;
  const td = (v, r, c) => `<td style="text-align:${r ? "right" : "left"};padding:6px 8px;border-bottom:1px solid #222934;color:${c || "#C9D1D9"}">${v}</td>`;
  return `<section class="panel" aria-label="Which step got slower"><div class="ph">${title}<span class="sub">${t.runs} full green gate(s) in 14 days${t.machine ? " on " + esc(t.machine) : ""}</span></div>
<p class="sub" style="margin:0;line-height:1.5">A step is marked when its last 5 gates took at least 2 minutes and a quarter longer than the 7 days before, and it grew clearly more than the other steps. The gate named is where it was first seen, which does not say who caused it. Gates with a step cut short or a rerun are left out.${t.runs < t.need ? ` It needs ${t.need} gates to compare; there are ${t.runs} so far.` : ""}</p>${chart}
<div style="overflow-x:auto;margin-top:10px"><table style="width:100%;min-width:620px;border-collapse:collapse;font-size:13px"><thead><tr>${th("Step")}${th("Week before", 1)}${th("Last 5 gates", 1)}${th("Change", 1)}${th("Finished last", 1)}${th("First gate at the new level")}</tr></thead><tbody>
${t.steps.map(s => `<tr>${td(esc(s.step))}${td(s.before == null ? "too few" : mmss(s.before), 1)}${td(mmss(s.now), 1)}${td(s.before == null ? "-" : (Math.abs(s.now - s.before) < 0.5 ? "" : s.now < s.before ? "-" : "+") + mmss(Math.abs(s.now - s.before)) + (s.slower ? " slower" : ""), 1, s.slower ? "#ff9d73" : "")}${td(s.last_to_finish + " of " + t.runs, 1)}${td(s.first ? esc(when(s.first.at_ms) + ": " + issuesOf(s.first.members)) : "")}</tr>`).join("")}</tbody></table></div></section>`;
}

function gateDays(days) {
  const more = days.length > 31, rows = days.slice(-31).map(d => Object.assign({ok: d.minutes - d.red_minutes, sum: d.minutes + (d.wait_minutes || 0)}, d)), max = Math.max(1, ...rows.map(r => r.sum));
  const bar = (v, c, t) => v > 0 ? `<span title="${esc(t + " " + Math.round(v) + " min")}" style="width:${v / max * 100}%;background:${c};border-radius:3px"></span>` : "";
  return `<section class="panel" aria-label="Gate cost per day"><div class="ph"><h2>What the gate cost per day</h2><span class="sub">minutes, UTC days${more ? "; the newest 31, the table below has them all" : ""}</span></div>
${legend([swatch("#3987e5", "passed"), swatch(C.bad, "red"), swatch(G.wait, "waited for memory before starting")])}
<div style="display:grid;grid-template-columns:auto minmax(0,1fr) auto auto;gap:8px 14px;font-size:13px;align-items:center"><span class="sub">Day</span><span></span><span class="sub" style="text-align:right">All three</span><span class="sub" style="text-align:right">Per landed issue</span>
${rows.map(r => `<span>${esc(dayOf(r.day_ms, true))}${r.partial ? " (part)" : ""}</span><span style="display:flex;gap:2px;height:20px">${bar(r.ok, "#3987e5", "passed")}${bar(r.red_minutes, C.bad, "red")}${bar(r.wait_minutes, G.wait, "waited for memory")}</span><span style="text-align:right">${Math.round(r.sum)}${r.wait_minutes == null && r.runs ? " (wait not recorded)" : ""}</span><span style="text-align:right;font-weight:600">${r.landed ? (r.sum / r.landed).toFixed(0) : "-"}</span>`).join("")}</div></section>`;
}

function gateSteps(d) {
  gateData = d;
  const one = d.runs.length ? gateOne(d) : `<div class="ph"><h2>One gate run</h2></div><p class="sub" style="margin:0;line-height:1.5">No gate has recorded its steps yet. aiq records them when the gate prints a line <span class="mono">start &lt;step&gt;</span> as a step begins and <span class="mono">ok &lt;step&gt; (m:ss)</span> or <span class="mono">FAIL &lt;step&gt; (m:ss)</span> as it ends.</p>`;
  return `<section class="panel" id="gate-one" aria-label="One gate run">${one}</section>${gateTrend(d)}${gateDays(d.days)}`;
}
document.addEventListener("change", e => {
  if (e.target.id !== "gate-run" || !gateData) return;
  gateRun = +e.target.value;
  $("#gate-one").innerHTML = gateOne(gateData);
});
