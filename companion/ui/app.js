"use strict";

const byId = (id) => document.getElementById(id);
const invoke = (name) => window.__TAURI__.core.invoke(name);
const copy = byId("copy");
let timer;
let fetching = false;
let copying = false;
let shownCode;
let lastDevices;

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
  try {
    const snapshot = await invoke("companion_status");
    if (!document.hidden) render(snapshot);
  } catch (error) {
    shownCode = null;
    byId("code").textContent = "—";
    copy.disabled = true;
    showError(message(error));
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

byId("hide").addEventListener("click", async () => {
  try { await invoke("hide_to_tray"); } catch (error) { showError(message(error)); }
});
document.addEventListener("visibilitychange", refresh);
window.addEventListener("focus", refresh);
refresh();
