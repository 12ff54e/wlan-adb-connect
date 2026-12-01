"use strict";

const byId = (id) => document.getElementById(id);
const DEFAULT_PORT = 47831;
const primary = byId("primary");
const hostInput = byId("host");
const companionPort = byId("pc-port");
const keyInput = byId("key");
const connectPort = byId("connect-port");
const pairingCode = byId("code");
const pairingPort = byId("pair-port");
const pairingConnectPort = byId("pair-connect-port");
let pc = { host: "", port: DEFAULT_PORT, configured: false };
let view = "home";
let busy = false;
let permissionCheck = 0;
let requestingPermission = false;
let legacyKey = false;
let debuggingState = "unknown";
let debuggingRead = null;
let debuggingTimer;
let debuggingStops = 0;
let openingDeveloperOptions = false;

function invoke(command, args) {
  if (!window.__TAURI__?.core?.invoke) {
    throw new Error("Open Wi-Fi ADB in the installed app to contact your PC.");
  }
  return window.__TAURI__.core.invoke(command, args);
}

function showFeedback(section, message = "", ok = true) {
  const box = byId(section + "-feedback");
  box.hidden = !message;
  box.classList.toggle("error", !ok);
  box.textContent = message;
}

function errorMessage(err) {
  return typeof err === "string" ? err : err?.message || "The request failed. Try again.";
}

function renderDiscoveryPermission(state) {
  byId("discovery-option").hidden = state !== "prompt" && state !== "denied";
  byId("discovery-hint").textContent = state === "denied"
    ? "If no prompt opens, allow local network access in Android Settings under Apps → Wi-Fi ADB → Permissions. You can also enter the port manually."
    : "Let this phone find its wireless debugging ports when they change.";
}

async function checkDiscoveryPermission() {
  if (document.hidden || requestingPermission) return;
  const check = ++permissionCheck;
  try {
    const state = await invoke("get_discovery_permission");
    if (check === permissionCheck) renderDiscoveryPermission(state);
  } catch {
    // Keep the last known state. Returning to the app checks the permission again.
  }
}

byId("allow-discovery").addEventListener("click", async () => {
  if (busy) return;
  const button = byId("allow-discovery");
  ++permissionCheck;
  requestingPermission = true;
  setBusy(true, button, "Waiting for Android…");
  try {
    const state = await invoke("request_discovery_permission");
    renderDiscoveryPermission(state);
    const enabled = state === "granted" || state === "unneeded";
    showFeedback("home", enabled ? "Local discovery is available." : "Local discovery permission is off.", enabled);
  } catch (err) {
    showFeedback("home", errorMessage(err), false);
  } finally {
    setBusy(false, button);
    requestingPermission = false;
    if (byId("discovery-option").hidden && view === "home") primary.focus({ preventScroll: true });
  }
});
document.addEventListener("visibilitychange", checkDiscoveryPermission);

function updateAdbControls() {
  const off = debuggingState === "disabled";
  byId("debugging-off").hidden = !off;
  primary.disabled = busy || (pc.configured && off);
  byId("home-qr").disabled = busy || off;
  byId("open-pair").disabled = busy || off;
  byId("pair-submit").disabled = busy || off;
  byId("assist-qr").disabled = busy || off;
  byId("open-developer-options").disabled = openingDeveloperOptions;
}

byId("open-developer-options").addEventListener("click", async () => {
  if (openingDeveloperOptions) return;
  openingDeveloperOptions = true;
  byId("open-developer-options").disabled = true;
  byId("developer-options-error").hidden = true;
  try {
    await invoke("open_developer_options");
  } catch {
    byId("developer-options-error").hidden = false;
  } finally {
    openingDeveloperOptions = false;
    updateAdbControls();
  }
});

function checkDebuggingState() {
  if (debuggingRead) return debuggingRead;
  debuggingRead = Promise.resolve()
    .then(() => invoke("get_wireless_debugging_state"))
    .catch(() => "unknown")
    .then((state) => {
      if (state === "disabled" && debuggingState !== state) {
        ++debuggingStops;
        byId("developer-options-error").hidden = true;
        showFeedback("home");
        showFeedback("pair");
        showFeedback("assist");
        pairingCode.value = "";
      }
      debuggingState = state;
      updateAdbControls();
    })
    .finally(() => { debuggingRead = null; });
  return debuggingRead;
}

function watchDebuggingState() {
  clearInterval(debuggingTimer);
  if (document.hidden) return;
  checkDebuggingState();
  // Settings can change alongside the app in split screen without a focus event.
  debuggingTimer = setInterval(checkDebuggingState, 2000);
}

document.addEventListener("visibilitychange", watchDebuggingState);
window.addEventListener("focus", watchDebuggingState);

function renderPc() {
  byId("pc-name").textContent = pc.configured ? pc.host : "No PC saved";
  byId("pc-detail").textContent = pc.configured
    ? "Companion port " + pc.port
    : "Add the PC that runs adb for this phone.";
  primary.textContent = pc.configured ? "Connect" : "Set up PC";
  byId("home-qr").hidden = !pc.configured;
  byId("open-settings").hidden = view !== "home" || !pc.configured;
  byId("connection-options").hidden = !pc.configured;
  updateAdbControls();
}

function refreshKeyHint() {
  const samePc = pc.configured && hostInput.value.trim() === pc.host
    && Number(companionPort.value) === pc.port;
  keyInput.required = !samePc;
  byId("key-hint").textContent = samePc
    ? "Leave blank to keep this PC linked."
    : legacyKey ? "Paste the 43-character companion key."
                : "The six-digit code changes every minute.";
}

function setKeyMode(legacy) {
  legacyKey = legacy;
  keyInput.value = "";
  const length = legacy ? "43" : "6";
  keyInput.setAttribute("minlength", length);
  keyInput.setAttribute("maxlength", length);
  keyInput.pattern = legacy ? "[A-Za-z0-9_\\-]{43}" : "[0-9]{6}";
  keyInput.inputMode = legacy ? "text" : "numeric";
  byId("key-label").textContent = legacy ? "Legacy companion key" : "PC setup code";
  byId("key-mode").textContent = legacy ? "Use a six-digit setup code" : "Use a legacy key";
  refreshKeyHint();
}

byId("key-mode").addEventListener("click", () => {
  setKeyMode(!legacyKey);
  keyInput.focus();
});

function showView(next, focusTitle = true) {
  if (next === "pair" && !pc.configured) next = "home";
  if (next !== view) {
    pairingCode.value = "";
    pairingPort.value = "";
    pairingPort.setCustomValidity("");
    pairingConnectPort.value = next === "pair" ? connectPort.value : "";
    pairingConnectPort.setCustomValidity("");
    keyInput.value = "";
    byId("pair-form").querySelector("details").open = Boolean(pairingConnectPort.value);
  }
  for (const section of ["home", "settings", "pair"]) {
    byId(section).hidden = section !== next;
  }
  view = next;
  if (next === "settings") {
    hostInput.value = pc.host;
    companionPort.value = pc.port || DEFAULT_PORT;
    setKeyMode(false);
    showFeedback(next);
  } else if (next === "pair") {
    showFeedback(next);
    showFeedback("assist");
  }
  renderPc();
  if (focusTitle) {
    byId(next + "-title").focus();
    window.scrollTo(0, 0);
  }
}

function openView(next) {
  if (busy) return;
  history.pushState({ view: next }, "");
  showView(next);
}

function goHome() {
  if (history.state?.view && history.state.view !== "home") history.back();
  showView("home");
}

function setBusy(value, button, label) {
  busy = value;
  for (const control of document.querySelectorAll("button, input")) {
    control.disabled = value;
  }
  updateAdbControls();
  if (button) {
    if (value) {
      button.dataset.restingLabel = button.textContent;
      button.textContent = label;
    } else {
      button.textContent = button.dataset.restingLabel;
      delete button.dataset.restingLabel;
    }
  }
}

function portValue(input) {
  const raw = input.value.trim();
  const port = Number(raw);
  input.setCustomValidity(raw && (!/^[0-9]{1,5}$/.test(raw) || port < 1 || port > 65535)
    ? "Enter a port from 1 to 65535." : "");
  if (!input.validity.valid) {
    const details = input.closest("details");
    if (details) details.open = true;
    input.reportValidity();
    return undefined;
  }
  return raw ? port : null;
}

function updatePortState() {
  byId("port-state").textContent = connectPort.value.trim() || "Automatic";
}

async function runAdb(pair) {
  if (busy || debuggingState === "disabled") return;
  const port = portValue(pair ? pairingPort : connectPort);
  if (port === undefined) return;
  const connectAfterPair = pair ? portValue(pairingConnectPort) : null;
  if (connectAfterPair === undefined) return;
  const button = pair ? byId("pair-submit") : primary;
  const code = pairingCode.value;
  showFeedback(view);
  setBusy(true, button, pair ? "Pairing…" : "Connecting…");
  let reply;
  const stopsAtStart = debuggingStops;
  try {
    await checkDebuggingState();
    if (debuggingStops !== stopsAtStart) return;
    reply = pair
      ? await invoke("pair_phone", { port, code, connectPort: connectAfterPair })
      : await invoke("connect_phone", { port });
  } catch (err) {
    reply = { ok: false, message: errorMessage(err) };
  } finally {
    setBusy(false, button);
  }
  if (debuggingStops !== stopsAtStart) return;
  if (pair && reply.ok && view === "pair") goHome();
  showFeedback(view, reply.message, reply.ok);
}

byId("settings-form").addEventListener("submit", async (event) => {
  event.preventDefault();
  if (busy) return;
  const host = hostInput.value.trim();
  const port = portValue(companionPort);
  if (!port) return;
  const button = event.currentTarget.querySelector('button[type="submit"]');
  const secret = keyInput.value.trim();
  const enrolling = !legacyKey && Boolean(secret);
  showFeedback("settings");
  setBusy(true, button, enrolling ? "Linking to PC…" : "Saving…");
  try {
    if (enrolling && await invoke("get_discovery_permission") === "prompt") {
      const state = await invoke("request_discovery_permission");
      renderDiscoveryPermission(state);
    }
    await invoke("save_pc", { host, port, secret });
    if (pc.host !== host || pc.port !== port) {
      connectPort.value = "";
      updatePortState();
    }
    pc = { host, port, configured: true };
    goHome();
    showFeedback("home", "PC saved.");
  } catch (err) {
    showFeedback(view, errorMessage(err), false);
  } finally {
    setBusy(false, button);
  }
});

byId("pair-form").addEventListener("submit", (event) => {
  event.preventDefault();
  runAdb(true);
});
async function assistQrPairing() {
  if (busy || debuggingState === "disabled") return;
  const stopsAtStart = debuggingStops;
  let stopListening;
  showFeedback("assist", "Preparing QR pairing…");
  setBusy(true);
  try {
    await checkDebuggingState();
    if (debuggingStops !== stopsAtStart) return;
    let permission = await invoke("get_discovery_permission");
    if (permission === "prompt") permission = await invoke("request_discovery_permission");
    renderDiscoveryPermission(permission);
    if (permission !== "granted" && permission !== "unneeded") {
      throw new Error("Allow Nearby devices in Android Settings → Apps → Wi-Fi ADB → Permissions, then try again.");
    }
    stopListening = await window.__TAURI__.event.listen("qr-scan-ready", () => {
      if (debuggingStops === stopsAtStart) {
        showFeedback("assist", "Ready to scan. In Android Settings, open Wireless debugging → Pair device with QR code and scan the QR on your PC.");
      }
    });
    const reply = await invoke("assist_qr_pairing");
    if (debuggingStops === stopsAtStart) showFeedback("assist", reply.message, reply.ok);
  } catch (error) {
    if (debuggingStops === stopsAtStart) showFeedback("assist", errorMessage(error), false);
  } finally {
    if (stopListening) stopListening();
    setBusy(false);
  }
}
byId("assist-qr").addEventListener("click", assistQrPairing);
byId("home-qr").addEventListener("click", () => {
  if (!pc.configured || busy || debuggingState === "disabled") return;
  openView("pair");
  assistQrPairing();
});
primary.addEventListener("click", () => pc.configured ? runAdb(false) : openView("settings"));
byId("open-settings").addEventListener("click", () => openView("settings"));
byId("open-pair").addEventListener("click", () => openView("pair"));
for (const button of document.querySelectorAll("[data-back]")) button.addEventListener("click", goHome);
hostInput.addEventListener("input", refreshKeyHint);
companionPort.addEventListener("input", refreshKeyHint);
connectPort.addEventListener("input", updatePortState);
for (const input of [companionPort, connectPort, pairingPort, pairingConnectPort]) {
  input.addEventListener("input", () => input.setCustomValidity(""));
  input.addEventListener("invalid", () => {
    const details = input.closest("details");
    if (details) details.open = true;
  });
}
window.addEventListener("popstate", (event) => showView(event.state?.view || "home"));
window.addEventListener("keydown", (event) => {
  if (!busy && event.key === "Escape" && view !== "home") goHome();
});

async function loadPc() {
  history.replaceState({ view: "home" }, "");
  setBusy(true);
  try {
    pc = await invoke("get_pc");
  } catch (err) {
    showFeedback("home", errorMessage(err), false);
  } finally {
    showView("home", false);
    setBusy(false);
  }
}
loadPc();
checkDiscoveryPermission();
watchDebuggingState();
