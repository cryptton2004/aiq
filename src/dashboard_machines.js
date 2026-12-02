// ---- Machines: this PC (the host) and the agents that joined it ----
let machines = null; async function loadMachines() { machines = await get("/api/machines").catch(() => machines); }
function machinesPanel() {
  if (!machines || !machines.machines) return "";
  const mg = machines.migrate || {}, moving = mg.state === "draining" || mg.state === "ready";
  const banner = mg.state === "done" ? `<div class="panel" role="alert" style="border-color:${C.warn};color:${C.warn};padding:10px 14px;margin-bottom:10px">The host role moved to ${esc(mg.to)}: open its dashboard (${esc(mg.addr || "")}). This PC now works as its agent.</div>`
    : moving ? `<div class="panel" role="status" style="border-color:${C.warn};padding:10px 14px;margin-bottom:10px">Handing the host role to <strong>${esc(mg.to)}</strong> (${esc(mg.state)}): no new work starts; it moves once running jobs end. <button class="opt" style="min-height:30px;padding:4px 10px" data-migrate="" data-label="Cancel the handover">Cancel the handover</button></div>`
    : mg.state === "failed" ? `<div class="sub" style="color:${C.bad};margin-bottom:8px">The last handover to ${esc(mg.to)} failed: ${esc(mg.reason || "")}</div>` : "";
  const agents = machines.machines.filter(m => m.role === "agent");
  const row = m => {
    const state = m.role === "host" ? `<span style="color:${C.ok}">host (this PC)</span>`
      : m.online ? `<span style="color:${C.ok}">online</span>` : `<span style="color:${C.bad}">offline</span>`;
    const slots = m.role === "host" ? `${m.busy} job(s) running` : `${m.busy} of ${m.slots || 0} slot(s) busy`;
    const miss = (m.missing || []).map(x => `<div class="sub" style="color:${C.warn}">missing: ${esc(x.name)}${x.fix ? " (" + esc(x.fix) + ")" : ""}</div>`).join("");
    const can = m.role === "agent" && m.online && !moving && mg.state !== "done";
    return `<div class="line" style="grid-template-columns:minmax(120px,1fr) 120px minmax(140px,1fr) auto;align-items:start"><span class="mono">${esc(m.name)}</span><span>${state}</span><span class="sub">${esc(slots)}${m.version ? " · aiq " + esc(m.version) : ""}${miss}</span>
${can ? `<button class="opt" style="min-height:30px;padding:4px 10px" data-migrate="${esc(m.name)}" data-label="Migrate host to ${esc(m.name)}">Migrate host to this agent</button>` : "<span></span>"}</div>`;
  };
  return `<section id="machines" class="panel" aria-label="Machines"><div class="ph"><h2>Machines</h2><span class="sub">${agents.length ? agents.filter(m => m.online).length + " of " + agents.length + " agent(s) online" : "no agent yet: aiq agent on another PC joins this one"}</span></div>
${banner}${machines.machines.map(row).join("")}</section>`;
}
async function migrate(b) {
  if (!confirmDrop(b)) return;
  const to = b.dataset.migrate;
  const r = await fetch("/api/machines/migrate", {method: "POST", headers: {"Content-Type": "application/json", "X-Aiq": "1"}, body: JSON.stringify(to ? {to} : {})});
  const j = await r.json().catch(() => ({}));
  if (!r.ok) return toast(j.error ? j.error.message : r.statusText, true);
  toast(to ? "Handing the host role to " + to + " once running jobs end" : "Handover cancelled");
  render();
}
