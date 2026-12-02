"use strict";

// Keep focus in the window without letting keystrokes activate or navigate controls.
for (const type of ["keydown", "keypress", "keyup"]) {
  window.addEventListener(type, (event) => {
    event.preventDefault();
    event.stopImmediatePropagation();
  }, { capture: true });
}

const byId = (id) => document.getElementById(id);
const invoke = (name) => window.__TAURI__.core.invoke(name);
const copy = byId("copy");
const qrDialog = byId("pair-dialog");
let timer;
let fetching = false;
let copying = false;
let shownCode;
let lastDevices;
let qrMatrix;
let qrRevision = 0;
let changingQr = false;

function message(error) {
  return typeof error === "string" ? error : error?.message || "The companion could not complete this action.";
}

function showError(text) {
  byId("error").textContent = text;
  byId("error").hidden = !text;
}

function renderDevices(devices, error) {
  const fingerprint = JSON.stringify([devices, error]);
  if (fingerprint === lastDevices) return;
  lastDevices = fingerprint;
  const list = byId("device-list");
  list.replaceChildren();
  byId("device-count").textContent = error ? "" : String(devices.length);
  byId("device-message").textContent = error || (devices.length ? "" : "No devices connected.");
  if (error) return;
  for (const device of devices) {
    const item = document.createElement("li");
    const identity = document.createElement("div");
    const serial = document.createElement("span");
    serial.className = "device-id";
    serial.textContent = device.serial;
    if (device.model) {
      const name = document.createElement("strong");
      name.textContent = device.model.replaceAll("_", " ");
      identity.append(name);
    }
    identity.append(serial);
    const state = document.createElement("span");
    state.className = "device-state";
    state.dataset.online = String(device.state === "device");
    state.textContent = ({device: "Connected", offline: "Offline", unauthorized: "Awaiting authorization"})[device.state] ?? device.state;
    item.append(identity, state);
    list.append(item);
  }
}

function drawQr(modules) {
  const svg = byId("pair-qr");
  if (!modules?.length) {
    svg.setAttribute("hidden", "");
    byId("qr-modules").removeAttribute("d");
    qrMatrix = null;
    return;
  }
  const matrix = JSON.stringify(modules);
  if (matrix === qrMatrix) return;
  // Leave a four-module quiet zone inside the white square on every edge.
  const size = modules.length + 8;
  svg.setAttribute("viewBox", `0 0 ${size} ${size}`);
  const path = [];
  for (const [y, row] of modules.entries()) {
    for (const [x, dark] of row.entries()) {
      if (dark) path.push(`M${x + 4} ${y + 4}h1v1h-1z`);
    }
  }
  byId("qr-modules").setAttribute("d", path.join(""));
  svg.removeAttribute("hidden");
  qrMatrix = matrix;
}

function renderQr(qr) {
  const result = byId("qr-result");
  if (qr.state === "idle" && result.dataset.state === "error") return;
  const waiting = qr.state === "waiting";
  const active = waiting || qr.state === "pairing";
  drawQr(waiting ? qr.modules : null);
  byId("qr-instructions").hidden = !waiting;
  const detail = qr.message || "Pairing stopped. Generate a new code to try again.";
  if (result.textContent !== detail) result.textContent = detail;
  result.dataset.state = qr.state;
  const countdown = byId("qr-countdown");
  countdown.hidden = !waiting;
  countdown.textContent = waiting ? `Expires in ${qr.seconds_remaining}s` : "";
  byId("qr-new").hidden = active || qr.state === "starting";
  byId("qr-close").textContent = waiting || qr.state === "starting" ? "Cancel" : "Close";
}

function qrBusy(value) {
  changingQr = value;
  byId("qr-new").disabled = byId("qr-close").disabled = value;
}

async function startQr() {
  if (changingQr) return;
  qrRevision++;
  if (!qrDialog.open) qrDialog.showModal();
  renderQr({state: "starting", message: "Preparing pairing code…"});
  qrBusy(true);
  try {
    renderQr(await invoke("start_qr_pairing"));
  } catch (error) {
    renderQr({state: "error", message: message(error)});
  } finally {
    qrBusy(false);
    byId("qr-close").focus();
  }
}

async function closeQr() {
  if (changingQr) return;
  qrRevision++;
  qrBusy(true);
  try {
    if (byId("qr-result").dataset.state !== "pairing") {
      const status = await invoke("cancel_qr_pairing");
      if (status?.state === "pairing") {
        renderQr(status);
        return;
      }
    }
    drawQr(null);
    qrDialog.close();
    byId("show-qr").focus();
  } catch (error) {
    renderQr({state: "error", message: message(error)});
  } finally {
    qrBusy(false);
  }
}

function render(snapshot) {
  const status = byId("listener-status");
  status.textContent = snapshot.listening ? "Listening" : "Not listening";
  status.className = "status " + (snapshot.listening ? "online" : "offline");
  byId("listener-message").textContent = snapshot.listener_message;
  const addresses = byId("addresses");
  const list = snapshot.addresses || [];
  if (addresses.dataset.value !== list.join(",")) {
    addresses.dataset.value = list.join(",");
    addresses.replaceChildren(...list.map((address) => {
      const item = document.createElement("li");
      item.textContent = address;
      return item;
    }));
  }
  if (shownCode !== snapshot.setup_code) byId("copy-result").textContent = "";
  shownCode = snapshot.setup_code;
  byId("code").textContent = shownCode || "—";
  copy.disabled = !shownCode || copying;
  const seconds = snapshot.seconds_remaining;
  byId("expiry-text").textContent = shownCode
    ? `Expires in ${seconds}s`
    : snapshot.listening ? `New code in ${seconds}s` : "Available when the listener is running.";
  renderDevices(snapshot.devices, snapshot.adb_error);
  byId("activity").textContent = snapshot.last_activity || "";
  byId("activity").hidden = !snapshot.last_activity;
}

async function refresh() {
  clearTimeout(timer);
  if (document.hidden || fetching) return;
  fetching = true;
  const revision = qrRevision;
  try {
    const snapshot = await invoke("companion_status");
    if (!document.hidden) {
      render(snapshot);
      if (qrDialog.open && !changingQr && revision === qrRevision) renderQr(snapshot.qr_pairing);
    }
  } catch (error) {
    shownCode = null;
    byId("code").textContent = "—";
    copy.disabled = true;
    showError(message(error));
    if (qrDialog.open && !changingQr && revision === qrRevision) {
      renderQr({state: "error", message: message(error)});
    }
  } finally {
    fetching = false;
    if (!document.hidden) timer = setTimeout(refresh, 1000);
  }
}

copy.addEventListener("click", async () => {
  copying = true;
  copy.disabled = true;
  showError("");
  try {
    await invoke("copy_setup_code");
    await refresh();
    byId("copy-result").textContent = "Code copied";
  } catch (error) {
    showError(message(error));
  } finally {
    copying = false;
    copy.disabled = !shownCode;
  }
});

byId("show-qr").addEventListener("click", startQr);
byId("qr-new").addEventListener("click", startQr);
byId("qr-close").addEventListener("click", closeQr);
qrDialog.addEventListener("cancel", (event) => event.preventDefault());
byId("hide").addEventListener("click", async () => {
  try { await invoke("hide_to_tray"); } catch (error) { showError(message(error)); }
});
document.addEventListener("visibilitychange", refresh);
window.addEventListener("focus", refresh);
refresh();
