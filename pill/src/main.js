// Pill overlay state machine (PRD §8.2). Exposes window.siangPill as the
// real API surface for backend wiring (Rust emits Tauri events -> call these);
// window.siangDemo drives a self-contained visual walkthrough of every state
// for design verification without a real hotkey/ASR backend attached yet.

const pill = document.getElementById("pill");
const waveform = document.getElementById("waveform");
const errorEl = document.getElementById("errorText");
const mutedLabelEl = document.getElementById("mutedLabel");
const cancelBtn = document.getElementById("cancelBtn");

const chevronUpBtn = document.getElementById("chevronUpBtn");
const micBtn = document.getElementById("micBtn");
const deviceMenu = document.getElementById("deviceMenu");
const deviceItems = document.querySelectorAll(".device-item");

const transcriptBtn = document.getElementById("transcriptBtn");
const transcriptPopup = document.getElementById("transcriptPopup");
const closeTranscriptBtn = document.getElementById("closeTranscriptBtn");
const copyTranscriptBtn = document.getElementById("copyTranscriptBtn");
const popupTranscriptContent = document.getElementById("popupTranscriptContent");

let fullTranscriptLog = "";

const BAR_COUNT = 18;
const bars = [];
for (let i = 0; i < BAR_COUNT; i++) {
  const bar = document.createElement("div");
  bar.className = "bar";
  waveform.appendChild(bar);
  bars.push(bar);
}

// Thai codepoint range check
const THAI_RE = /[฀-๿]+/g;

function renderMixedScript(container, text) {
  container.textContent = "";
  if (!text) return;
  let lastIndex = 0;
  let match;
  THAI_RE.lastIndex = 0;
  while ((match = THAI_RE.exec(text)) !== null) {
    if (match.index > lastIndex) {
      container.appendChild(document.createTextNode(text.slice(lastIndex, match.index)));
    }
    const span = document.createElement("span");
    span.className = "thai";
    span.textContent = match[0];
    container.appendChild(span);
    lastIndex = match.index + match[0].length;
  }
  if (lastIndex < text.length) {
    container.appendChild(document.createTextNode(text.slice(lastIndex)));
  }
}

let clickThroughState = null;
function setClickThrough(ignore) {
  if (clickThroughState === ignore) return;
  clickThroughState = ignore;
  if (window.__TAURI__) {
    window.__TAURI__.core.invoke("set_click_through", { ignore }).catch(() => {});
  }
}

let mutedTimer = null;
window.__siangLog = null;

function setState(state) {
  pill.dataset.state = state;
  if (window.__siangLog) window.__siangLog(`pill state -> ${state}`);
  // Enable clicks (set_click_through(false)) whenever the pill is visible on screen
  setClickThrough(state === "hidden");
}

function appendToTranscript(text) {
  if (!text) return;
  fullTranscriptLog = text;
  renderMixedScript(popupTranscriptContent, fullTranscriptLog);
  popupTranscriptContent.scrollTop = popupTranscriptContent.scrollHeight;
}

/** Real API surface */
window.siangPill = {
  hide() {
    clearTimeout(mutedTimer);
    setState("hidden");
  },
  arm() {
    setState("arming");
  },
  listening() {
    setState("listening");
    clearTimeout(mutedTimer);
  },
  /** rms in [0,1] for one 40ms frame -- scale bar heights with dynamic spectrum equalizer. */
  pushWaveformFrame(rms) {
    clearTimeout(mutedTimer);
    if (pill.dataset.state === "muted") setState("listening");
    const baseHeight = 4;
    const maxHeight = 24;
    const available = maxHeight - baseHeight;

    const spectrumWeights = [
      0.25, 0.40, 0.60, 0.75, 0.85, 0.95, 1.00, 0.90, 0.95,
      0.95, 0.90, 1.00, 0.95, 0.85, 0.75, 0.60, 0.40, 0.25
    ];

    for (let i = 0; i < bars.length; i++) {
      const weight = spectrumWeights[i] || 0.5;
      const dynamicPulse = 0.85 + 0.3 * Math.sin(i * 1.8 + rms * 12);
      const targetHeight = Math.round(baseHeight + rms * available * weight * dynamicPulse);
      const clamped = Math.max(4, Math.min(24, targetHeight));
      bars[i].style.height = `${clamped}px`;
    }
  },
  transcribing(committed, provisional) {
    setState("transcribing");
    const text = (committed || "") + (provisional || "");
    if (text) appendToTranscript(text);
  },
  processing() {
    setState("processing");
  },
  success(injectedText) {
    if (injectedText) {
      console.log("[siang] injected:", injectedText);
      appendToTranscript(injectedText);
    }
    setState("success");
    setTimeout(() => setState("hidden"), 180);
  },
  error(message) {
    setState("error");
    errorEl.textContent = message;
    setTimeout(() => {
      if (pill.dataset.state === "error") setState("hidden");
    }, 4000);
  },
};

// Toggle Device Selector Menu
// Enable native window dragging when clicking & holding on pill background
pill.addEventListener("mousedown", (e) => {
  if (e.target.closest("button") || e.target.closest(".device-menu") || e.target.closest(".transcript-popup")) {
    return;
  }
  if (window.__TAURI__ && window.__TAURI__.window) {
    window.__TAURI__.window.getCurrentWindow().startDragging().catch(() => {});
  }
});

chevronUpBtn?.addEventListener("click", (e) => {
  e.stopPropagation();
  setClickThrough(false);
  deviceMenu.classList.toggle("hidden");
  if (!transcriptPopup.classList.contains("hidden")) transcriptPopup.classList.add("hidden");
  if (intervalMenu && !intervalMenu.classList.contains("hidden")) intervalMenu.classList.add("hidden");
});

micBtn?.addEventListener("click", (e) => {
  e.stopPropagation();
  setClickThrough(false);
  deviceMenu.classList.toggle("hidden");
  if (!transcriptPopup.classList.contains("hidden")) transcriptPopup.classList.add("hidden");
  if (intervalMenu && !intervalMenu.classList.contains("hidden")) intervalMenu.classList.add("hidden");
});

// Device Selector Item Selection
deviceItems.forEach((item) => {
  item.addEventListener("click", () => {
    deviceItems.forEach((i) => {
      i.classList.remove("active");
      const chk = i.querySelector(".check");
      if (chk) chk.style.display = "none";
    });
    item.classList.add("active");
    const check = item.querySelector(".check");
    if (check) check.style.display = "inline";

    const source = item.dataset.source;
    if (window.__siangLog) window.__siangLog(`selected audio source: ${source}`);
    if (window.__TAURI__) {
      window.__TAURI__.core.invoke("set_audio_source", { source }).catch(() => {});
    }
    deviceMenu.classList.add("hidden");
  });
});

// Interval Menu & Selector
const intervalBtn = document.getElementById("intervalBtn");
const intervalMenu = document.getElementById("intervalMenu");
const intervalLabel = document.getElementById("intervalLabel");
const intervalItems = document.querySelectorAll("#intervalList .device-item");

intervalBtn?.addEventListener("click", (e) => {
  e.stopPropagation();
  setClickThrough(false);
  intervalMenu.classList.toggle("hidden");
  if (!deviceMenu.classList.contains("hidden")) deviceMenu.classList.add("hidden");
  if (!transcriptPopup.classList.contains("hidden")) transcriptPopup.classList.add("hidden");
});

intervalItems.forEach((item) => {
  item.addEventListener("click", () => {
    intervalItems.forEach((el) => {
      el.classList.remove("active");
      const check = el.querySelector(".check");
      if (check) check.style.display = "none";
    });
    item.classList.add("active");
    const check = item.querySelector(".check");
    if (check) check.style.display = "inline";

    const seconds = parseInt(item.dataset.interval, 10) || 30;
    if (intervalLabel) intervalLabel.textContent = `${seconds}s`;
    if (window.__siangLog) window.__siangLog(`selected chunk interval: ${seconds}s`);
    intervalMenu.classList.add("hidden");

    if (window.__TAURI__) {
      window.__TAURI__.core.invoke("set_chunk_duration", { duration: seconds }).catch(() => {});
    }
  });
});

document.addEventListener("click", (e) => {
  if (!e.target.closest("#deviceMenu") && !e.target.closest("#micBtn") && !e.target.closest("#chevronUpBtn")) {
    deviceMenu?.classList.add("hidden");
  }
  if (!e.target.closest("#intervalMenu") && !e.target.closest("#intervalBtn")) {
    intervalMenu?.classList.add("hidden");
  }
});

// Toggle Transcript Window
transcriptBtn?.addEventListener("click", (e) => {
  e.stopPropagation();
  setClickThrough(false);
  transcriptPopup.classList.toggle("hidden");
  if (!deviceMenu.classList.contains("hidden")) deviceMenu.classList.add("hidden");
  if (intervalMenu && !intervalMenu.classList.contains("hidden")) intervalMenu.classList.add("hidden");
});

closeTranscriptBtn?.addEventListener("click", () => {
  transcriptPopup.classList.add("hidden");
});

const copyBtnText = document.getElementById("copyBtnText");

copyTranscriptBtn?.addEventListener("click", () => {
  const textToCopy = fullTranscriptLog.trim() || popupTranscriptContent?.innerText?.trim();
  if (textToCopy) {
    navigator.clipboard.writeText(textToCopy).then(() => {
      if (copyBtnText) copyBtnText.textContent = "Copied!";
      setTimeout(() => {
        if (copyBtnText) copyBtnText.textContent = "Copy";
      }, 1500);
    }).catch(() => {});
  }
});

cancelBtn.addEventListener("click", () => {
  if (window.__TAURI__) {
    window.__TAURI__.core.invoke("cancel_dictation").catch(() => {});
  }
  window.siangPill.hide();
});

errorEl.addEventListener("click", () => window.siangPill.hide());

// ---------------------------------------------------------------------------
// Demo harness: press D to run a scripted walkthrough of every state, or use
// window.siangDemo.* directly. Not part of the product surface.
// ---------------------------------------------------------------------------
function sleep(ms) {
  return new Promise((r) => setTimeout(r, ms));
}

async function demoCycle() {
  const p = window.siangPill;
  p.hide();
  await sleep(400);
  p.arm();
  await sleep(300);
  p.listening();
  for (let i = 0; i < 40; i++) {
    p.pushWaveformFrame(Math.random() * 0.8 + 0.1);
    await sleep(40);
  }
  await sleep(1800); // let muted-after-silence kick in for a beat
  p.listening();
  await sleep(200);
  p.transcribing("The ADS-B feed is dropping packets. ", "เชี่ยวชาญ ก็ได้");
  await sleep(1200);
  p.transcribing(
    "The ADS-B feed is dropping packets. ต้อง deploy ก่อน แล้วค่อย ",
    "check log นะ",
  );
  await sleep(1200);
  p.processing();
  await sleep(900);
  p.success();
  await sleep(600);
  p.error("Injection failed — copied to clipboard, press paste");
}

window.siangDemo = {
  cycle: demoCycle,
  set: (name, ...args) => window.siangPill[name]?.(...args),
};

window.siangPill.hide();

if (window.__TAURI__) {
  // Real backend attached (hook.rs + the ASR sidecar) -- drive the pill from
  // actual recording state, not the demo. No auto-cycle, no D-key demo here;
  // this is the real app.
  // Mirror the webview's console into the terminal -- this window has no
  // devtools in normal use, so without it frontend failures are invisible.
  const log = (msg) => {
    console.log(msg);
    window.__TAURI__.core.invoke("frontend_log", { message: msg }).catch(() => {});
  };
  window.__siangLog = log;
  window.addEventListener("error", (e) => log(`UNCAUGHT ERROR: ${e.message} @ ${e.filename}:${e.lineno}`));
  log("frontend booted, wiring real event listeners");

  const { listen } = window.__TAURI__.event;
  const wire = (name, handler) =>
    listen(name, (e) => {
      log(`received ${name} ${e.payload === undefined ? "" : JSON.stringify(e.payload)}`);
      handler(e);
    }).then(
      () => log(`listener attached: ${name}`),
      (err) => log(`FAILED to attach listener ${name}: ${err}`),
    );

  wire("siang-listening", () => window.siangPill.listening());
  wire("siang-processing", () => window.siangPill.processing());
  wire("siang-success", (e) => window.siangPill.success(e.payload));
  wire("siang-error", (e) => window.siangPill.error(e.payload));
  wire("siang-hidden", () => window.siangPill.hide());
  wire("siang-chunk", (e) => window.siangPill.transcribing(e.payload, ""));
  listen("siang-rms", (e) => window.siangPill.pushWaveformFrame(e.payload));
} else {
  // Previewed standalone in a plain browser tab (no Tauri backend) -- run the
  // scripted design-verification walkthrough instead. Press D to replay it.
  window.addEventListener("keydown", (e) => {
    if (e.key.toLowerCase() === "d") demoCycle();
  });
  demoCycle();
}
