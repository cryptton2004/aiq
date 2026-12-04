// ---- All settings: every key, its default, the file's value, the dashboard's (and when it ends) ----
// Unsaved edits and the chosen time survive the page's refresh.
const drafts = {}, spans = {};
let setFilter = "";
const SEL = 'style="font:inherit;font-size:13px;background:var(--inner);color:var(--text);border:1px solid #3A4350;border-radius:8px;padding:6px 8px;min-height:34px"';
const FOR = [[0, "until I reset it"], [4, "for 4 hours"], [24, "for 1 day"], [72, "for 3 days"], [168, "for 1 week"]];
const EDIT_NOTE = {local: "Command or path: only from this PC, not over the LAN.", identity: "Names branches, folders or sessions: only from this PC, never timed, refused while jobs run.", restart: "Applies when aiq serve starts again."};
function changedLine(d) {
  const c = d.settings_changed || [];
  if (!c.length) return "";
  const one = s => `<span class="mono">${esc(s.key)} = ${esc(s.value)}</span>${s.until_ms ? " until " + esc(when(s.until_ms)) : ""}`;
  return `<div class="panel" style="padding:10px 16px;border-color:${C.warn}"><span style="color:${C.warn};font-weight:600">${c.length} setting${c.length > 1 ? "s" : ""} changed on the dashboard:</span> ${c.map(one).join(", ")} <a href="#settings" style="margin-left:6px">Project settings</a></div>`;
}
function settingInput(r) {
  const k = r.key, v = drafts[k] != null ? drafts[k] : (r.dashboard != null ? r.dashboard : r.value != null ? r.value : "");
  const words = r.kind === "switch" ? ["on", "off"] : r.kind === "choice" ? r.choices : null;
  if (words) return `<select data-akey="${esc(k)}" aria-label="${esc(k)}" ${SEL}>${words.map(w => `<option${w === v ? " selected" : ""}>${esc(w)}</option>`).join("")}</select>`;
  return `<input type="text" data-akey="${esc(k)}" aria-label="${esc(k)}" value="${esc(v)}" placeholder="${esc(r.default || "unset")}" style="flex:1 1 220px;width:auto">`;
}
function settingRow(r) {
  const k = r.key, over = r.dashboard != null, show = v => v == null ? `<span class="sub">-</span>` : `<span class="mono" style="word-break:break-all">${esc(v)}</span>`;
  const span = spans[k] || 0;
  const timer = r.timed ? `<select data-aspan="${esc(k)}" aria-label="How long" ${SEL}>${FOR.map(([h, t]) => `<option value="${h}"${h === span ? " selected" : ""}>${t}</option>`).join("")}</select>` : "";
  const hide = !matches(r);
  return `<div class="line" data-arow="${esc(k)}" style="grid-template-columns:minmax(200px,1.1fr) minmax(0,2fr);${over ? "background:rgba(240,180,76,.07);" : ""}${hide ? "display:none" : ""}">
<div><div class="mono" style="font-weight:600">${esc(k)}${over ? ` <span style="color:${C.warn};font-size:12px">set here${r.until_ms ? " until " + esc(when(r.until_ms)) : ""}</span>` : ""}</div>
<div class="sub" style="font-size:12px;line-height:1.45;margin-top:3px">${esc(r.help)}${EDIT_NOTE[r.edit] ? " " + EDIT_NOTE[r.edit] : ""}</div></div>
<div><div class="sub" style="display:flex;flex-wrap:wrap;gap:4px 16px;font-size:12px"><span>default ${show(r.default)}</span><span>config file ${show(r.file)}</span><span>in force ${show(r.value)}</span></div>
<div class="field" style="margin-top:6px">${settingInput(r)}${timer}<button class="opt" style="min-height:34px;padding:6px 12px" data-aset="${esc(k)}">Save</button>${over ? `<button class="pill" data-areset="${esc(k)}" title="Back to the config file, or the default">Reset</button>` : ""}</div></div></div>`;
}
const matches = r => !setFilter || (r.key + " " + r.help).toLowerCase().includes(setFilter.toLowerCase());
function allSettings(d) {
  const rows = d.all || [], groups = [...new Set(rows.map(r => r.group))];
  const n = rows.filter(r => r.dashboard != null).length;
  return `<section class="panel" aria-label="All settings" id="allset"><div class="ph"><h2>All settings</h2><span class="sub">${n} changed here · values saved here win over ${esc(d.config_file || "the config file")} until Reset or their time ends; aiq run picks them up on its next tick</span></div>
<div class="field" style="margin-bottom:8px"><input type="text" id="setfilter" aria-label="Filter settings" placeholder="filter, e.g. review" value="${esc(setFilter)}"></div>
${groups.map(g => { const in_g = rows.filter(r => r.group === g); return `<div data-agroup${in_g.some(matches) ? "" : ' style="display:none"'}><h3 style="margin:16px 0 4px;font-size:14px">${esc(g)}</h3>${in_g.map(settingRow).join("")}</div>`; }).join("")}
<div class="field" style="margin-top:14px"><input type="text" id="setnewkey" aria-label="Another key" placeholder="another key of a family, e.g. engine.codex or pack.build.APP" style="flex:1 1 260px"><input type="text" id="setnewval" aria-label="Its value" placeholder="value" style="flex:1 1 260px"><button class="opt" style="min-height:34px;padding:6px 12px" data-anew="1">Add</button></div></section>`;
}
async function allSettingsAct(b) {
  const ds = b.dataset;
  const k = ds.aset || ds.areset || ($("#setnewkey").value || "").trim();
  const row = ds.anew ? null : b.closest("[data-arow]");
  const value = ds.areset ? "" : ds.anew ? $("#setnewval").value.trim() : (row.querySelector("[data-akey]").value || "").trim();
  const span = row && row.querySelector("[data-aspan]");
  const hours = span ? +span.value : 0;
  try { await act({do: "set", key: k, value, for_hours: hours}); } catch (_) { return; }
  delete drafts[k]; delete spans[k];
  toast(ds.areset ? k + ": back to the config file or the default" : k + " saved" + (hours ? " for " + FOR.find(f => f[0] === hours)[1].replace("for ", "") : ""));
  render();
}
document.addEventListener("input", e => {
  const t = e.target;
  if (t.id === "setfilter") {
    setFilter = t.value;
    const f = setFilter.toLowerCase();
    document.querySelectorAll("[data-agroup]").forEach(g => {
      let any = false;
      g.querySelectorAll("[data-arow]").forEach(r => { const on = !f || r.firstElementChild.textContent.toLowerCase().includes(f); r.style.display = on ? "" : "none"; any = any || on; });
      g.style.display = any ? "" : "none";
    });
  } else if (t.dataset.akey) drafts[t.dataset.akey] = t.value;
});
document.addEventListener("change", e => {
  const t = e.target;
  if (t.dataset.aspan) spans[t.dataset.aspan] = +t.value;
  else if (t.dataset.akey) drafts[t.dataset.akey] = t.value;
});
