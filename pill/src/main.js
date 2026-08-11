// Pill overlay state machine (PRD §8.2). Exposes window.siangPill as the
// real API surface for backend wiring (Rust emits Tauri events -> call these);
// window.siangDemo drives a self-contained visual walkthrough of every state
// for design verification without a real hotkey/ASR backend attached yet.

const pill = document.getElementById("pill");
const waveform = document.getElementById("waveform");
const committedEl = document.getElementById("committedText");
const provisionalEl = document.getElementById("provisionalText");
const errorEl = document.getElementById("errorText");
const mutedLabelEl = document.getElementById("mutedLabel");
const cancelBtn = document.getElementById("cancelBtn");

const BAR_COUNT = 24;
const bars = [];
for (let i = 0; i < BAR_COUNT; i++) {
  const bar = document.createElement("div");
  bar.className = "bar";
  waveform.appendChild(bar);
  bars.push(bar);
}

// Thai codepoint range check -- used to wrap Thai runs in .thai spans so they
// get their own font stack / line-height (§8.2), since committed/provisional
// text is frequently mixed-script within a single line rather than one
// language per element.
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

let clickThroughState = null; // avoid redundant IPC calls
function setClickThrough(ignore) {
  if (clickThroughState === ignore) return;
  clickThroughState = ignore;
  if (window.__TAURI__) {
    window.__TAURI__.core.invoke("set_click_through", { ignore }).catch(() => {});
  }
}

let mutedTimer = null;

// Set once the Tauri bridge is up (see below) so state changes are visible in
// the terminal log -- proves the UI actually transitioned, not just that an
// event was received.
window.__siangLog = null;

function setState(state) {
  pill.dataset.state = state;
  if (window.__siangLog) window.__siangLog(`pill state -> ${state}`);
  // Click-through only while idle/hidden/listening-with-no-interaction-needed;
  // interactive once there's a cancel button or text to click (§8.2 Interaction).
  setClickThrough(state === "hidden" || state === "arming" || state === "listening" || state === "muted");
}

/** Real API surface -- call these from Tauri event listeners once the backend emits them. */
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
    // The "No audio detected" state is only meaningful once something actually
    // feeds real audio levels via pushWaveformFrame(). Nothing does yet (the
    // sidecar doesn't stream RMS during a hold), so arming this timer on a bare
    // listening() made the pill claim "No audio detected" during every single
    // dictation -- including ones that transcribed fine. Re-enable this the
    // moment a real RMS feed exists, keyed off that feed going quiet, not off
    // the mere absence of a feed.
  },
  /** rms in [0,1] for one 40ms frame -- shift the bar strip left, push new bar right. */
  pushWaveformFrame(rms) {
    clearTimeout(mutedTimer);
    if (pill.dataset.state === "muted") setState("listening");
    const h = Math.max(4, Math.min(24, Math.round(rms * 24)));
    for (let i = 0; i < bars.length - 1; i++) {
      bars[i].style.height = bars[i + 1].style.height || "4px";
    }
    bars[bars.length - 1].style.height = `${h}px`;
  },
  transcribing(committed, provisional) {
    setState("transcribing");
    renderMixedScript(committedEl, committed || "");
    renderMixedScript(provisionalEl, provisional || "");
    committedEl.appendChild(provisionalEl); // keep them adjacent, provisional after committed
  },
  processing() {
    setState("processing");
  },
  success(injectedText) {
    if (injectedText) console.log("[siang] injected:", injectedText);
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
} else {
  // Previewed standalone in a plain browser tab (no Tauri backend) -- run the
  // scripted design-verification walkthrough instead. Press D to replay it.
  window.addEventListener("keydown", (e) => {
    if (e.key.toLowerCase() === "d") demoCycle();
  });
  demoCycle();
}
