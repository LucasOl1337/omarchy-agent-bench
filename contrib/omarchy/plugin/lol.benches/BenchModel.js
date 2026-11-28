.pragma library

function parseBar(text) {
  if (!text || text.length > 262144) return null;
  var data;
  try {
    data = JSON.parse(text);
  } catch (e) {
    return null;
  }
  if (!data || typeof data !== "object") return null;
  var benchesObj = data.benches && typeof data.benches === "object" ? data.benches : {};
  var names = Object.keys(benchesObj).sort(function(a, b) {
    if (a === "cofre") return -1;
    if (b === "cofre") return 1;
    return a.localeCompare(b);
  });
  var list = [];
  var anyHuman = false;
  var anyCoop = false;
  var anyPending = false;
  var anyWaiting = false;
  var totalMissions = 0;

  for (var i = 0; i < names.length; i++) {
    var name = names[i];
    var b = benchesObj[name];
    if (!b || typeof b !== "object") continue;
    var missions = Array.isArray(b.missions) ? b.missions : [];
    totalMissions += missions.length;
    var mode = String(b.mode || (b.human ? "humano" : (b.coop ? "coop" : "agente")));
    if (mode === "humano") anyHuman = true;
    if (mode === "coop") anyCoop = true;
    if (b.pending) anyPending = true;
    if (b.waiting) anyWaiting = true;
    list.push({
      name: name,
      workspace: b.workspace,
      monitor: b.monitor || "",
      peeked: b.peeked === true,
      owner: String(b.owner || "unknown"),
      kind: String(b.kind || "descartavel"),
      profileDescription: String(b.profile_description || ""),
      mode: mode,
      active: b.active === true,
      idleSeconds: typeof b.idle_seconds === "number" ? b.idle_seconds : null,
      missions: missions,
      pending: b.pending || null,
      waiting: b.waiting ? String(b.waiting) : ""
    });
  }

  return {
    updated: Number(data.updated || 0),
    station: data.station || null,
    benches: list,
    benchCount: list.length,
    missionCount: totalMissions,
    anyHuman: anyHuman,
    anyCoop: anyCoop,
    anyPending: anyPending,
    anyWaiting: anyWaiting,
    savedProfiles: Array.isArray(data.saved_profiles) ? data.saved_profiles : []
  };
}

function formatIdle(seconds) {
  if (seconds === null || seconds === undefined) return "parada";
  if (seconds < 60) return "ativa agora";
  var m = Math.floor(seconds / 60);
  if (m < 60) return "parada há " + m + " min";
  var h = Math.floor(m / 60);
  return "parada há " + h + " h " + (m % 60) + " min";
}

function modeLabel(mode) {
  if (mode === "humano") return "Pausada (você)";
  if (mode === "coop") return "Coop (juntos)";
  return "Agente";
}
