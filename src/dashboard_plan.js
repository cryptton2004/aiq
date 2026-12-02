// ---- Plan usage: each window the engine reports, with its reset day, time and hours left ----
const resetAt = t => { const d = new Date(t); return d.toLocaleDateString(undefined, {weekday: "short", day: "numeric", month: "short"}) + " " + hhmm(t); };
function untilIn(t) {
  const m = Math.round((t - Date.now()) / 6e4);
  if (m <= 0) return "due now";
  return m < 60 ? `in ${m} min` : `in ${Math.floor(m / 60)} h ${String(m % 60).padStart(2, "0")} min`;
}
function planUsage(d) {
  const u = d.plan_usage;
  if (!u || !u.info) return "";
  const i = u.info, w = i.unifiedWindows || {}, ms = r => typeof r === "number" ? r * (r < 1e12 ? 1000 : 1) : Date.parse(r);
  const left = x => x.remaining_percent ?? x.percent_left ?? (x.utilization != null ? Math.round(100 - x.utilization * (x.utilization <= 1 ? 100 : 1)) : null);
  const one = (name, x) => {
    const l = left(x), r = x.resets_at ?? x.reset_at ?? x.resetsAt, t = r == null ? NaN : ms(r);
    return `<span class="sub" data-plan="${esc(name)}">${esc(name)}${l != null ? ` left <strong style="color:#E6EDF3">${esc(l)}%</strong>` : `: <strong style="color:#E6EDF3">${esc(x.status || "reported")}</strong>`}${isNaN(t) ? "" : `, resets ${esc(resetAt(t))} <strong style="color:#E6EDF3">(${esc(untilIn(t))})</strong>`}</span>`;
  };
  const ws = [["five_hour", "5-hour plan"], ["seven_day", "Weekly plan"]].filter(([k]) => w[k]);
  return ws.length ? ws.map(([k, n]) => one(n, w[k])).join("") : one("Plan usage", i);
}
