"""
Audio capture -> 16kHz mono f32 ring buffer, with a lightweight energy-based VAD.

Note: PRD §9.5 specifies Silero VAD via ONNX Runtime for production. This
spike uses an RMS-threshold VAD instead — VAD quality is not one of the M1
risks (R1: streaming latency, R2: Thai token agreement); a simple gate is
enough to drive the streaming loop under test.
"""
import queue
import threading
import time
from dataclasses import dataclass

import numpy as np
import sounddevice as sd

TARGET_SR = 16000
FRAME_MS = 40


@dataclass
class VADConfig:
    rms_threshold: float = 0.012
    silence_hold_ms: float = 700


class _BufferedStream:
    """
    Shared resample + VAD + growing-buffer bookkeeping for any audio source.
    Subclasses just need to push native-rate mono frames via `_ingest(chunk, native_sr)`.
    """

    def __init__(self, vad: VADConfig = None):
        self.vad = vad or VADConfig()
        self.buf = np.zeros((0,), dtype=np.float32)
        self._buf_lock = threading.Lock()
        self.speech_active = False
        self.speech_onset_t = None
        self._silence_run_ms = 0.0
        self.last_rms = 0.0

    def _resample(self, x: np.ndarray, native_sr: int) -> np.ndarray:
        if native_sr == TARGET_SR:
            return x
        n_out = int(round(len(x) * TARGET_SR / native_sr))
        if n_out <= 0:
            return np.zeros((0,), dtype=np.float32)
        idx = np.linspace(0, len(x) - 1, n_out)
        return np.interp(idx, np.arange(len(x)), x).astype(np.float32)

    def _ingest(self, chunk: np.ndarray, native_sr: int):
        chunk16k = self._resample(chunk, native_sr)
        with self._buf_lock:
            self.buf = np.concatenate([self.buf, chunk16k])

        rms = float(np.sqrt(np.mean(chunk16k**2))) if len(chunk16k) else 0.0
        self.last_rms = rms
        frame_ms = len(chunk16k) / TARGET_SR * 1000
        if rms >= self.vad.rms_threshold:
            self._silence_run_ms = 0.0
            if not self.speech_active:
                self.speech_active = True
                self.speech_onset_t = time.perf_counter()
        else:
            self._silence_run_ms += frame_ms
            if self.speech_active and self._silence_run_ms >= self.vad.silence_hold_ms:
                self.speech_active = False

    def snapshot(self) -> np.ndarray:
        with self._buf_lock:
            return self.buf.copy()

    def reset_buffer_from(self, sample_index: int):
        with self._buf_lock:
            self.buf = self.buf[sample_index:]


class MicStream(_BufferedStream):
    """Captures mic audio, resamples to 16kHz mono, and exposes it as a growing buffer."""

    def __init__(self, device=None, vad: VADConfig = None):
        super().__init__(vad)
        self.device = device
        self._q: "queue.Queue[np.ndarray]" = queue.Queue()
        self._stream = None
        self._native_sr = None

    def _callback(self, indata, frames, time_info, status):
        self._q.put(indata[:, 0].astype(np.float32).copy())

    def start(self):
        device_info = sd.query_devices(self.device, "input")
        self._native_sr = int(device_info["default_samplerate"])
        self._stream = sd.InputStream(
            samplerate=self._native_sr,
            channels=1,
            dtype="float32",
            device=self.device,
            callback=self._callback,
            blocksize=int(self._native_sr * FRAME_MS / 1000),
        )
        self._stream.start()

    def stop(self):
        if self._stream:
            self._stream.stop()
            self._stream.close()
            self._stream = None

    def poll(self) -> bool:
        got_any = False
        while True:
            try:
                chunk = self._q.get_nowait()
            except queue.Empty:
                break
            got_any = True
            self._ingest(chunk, self._native_sr)
        return got_any


class SystemAudioStream(_BufferedStream):
    """
    Captures system (output) audio via WASAPI loopback — PRD §9.5/FR-2.2: no virtual
    audio device (BlackHole/VB-Cable) required.

    Backed by the `soundcard` package rather than `sounddevice`: the PortAudio build
    bundled with sounddevice on this machine doesn't expose WASAPI's loopback flag
    (`sd.WasapiSettings` takes no `loopback` kwarg here), but `soundcard` wraps the
    same WASAPI loopback mechanism directly and was verified to capture real
    playback audio (not silence) during development.
    """

    def __init__(self, vad: VADConfig = None, speaker_name: str = None):
        super().__init__(vad)
        import soundcard as sc

        self._sc = sc
        spk = sc.default_speaker() if speaker_name is None else sc.get_speaker(speaker_name)
        self._speaker_name = spk.name
        self._native_sr = 48000
        self._q: "queue.Queue[np.ndarray]" = queue.Queue()
        self._stop_flag = threading.Event()
        self._thread = None

    def start(self):
        self._stop_flag.clear()
        self._thread = threading.Thread(target=self._run, daemon=True)
        self._thread.start()

    def _run(self):
        import comtypes

        # soundcard's device enumeration/recording goes through COM (via comtypes) on
        # Windows; a background thread has no apartment initialized by default, which
        # fails enumeration with CO_E_NOTINITIALIZED (0x800401f0).
        comtypes.CoInitialize()
        try:
            mic = self._sc.get_microphone(id=self._speaker_name, include_loopback=True)
            chunk_samples = int(self._native_sr * FRAME_MS / 1000)
            with mic.recorder(samplerate=self._native_sr, channels=1) as rec:
                while not self._stop_flag.is_set():
                    data = rec.record(numframes=chunk_samples)  # blocks until chunk is ready
                    self._q.put(data[:, 0].astype(np.float32))
        finally:
            comtypes.CoUninitialize()

    def stop(self):
        self._stop_flag.set()
        if self._thread:
            self._thread.join(timeout=1.0)
            self._thread = None

    def poll(self) -> bool:
        got_any = False
        while True:
            try:
                chunk = self._q.get_nowait()
            except queue.Empty:
                break
            got_any = True
            self._ingest(chunk, self._native_sr)
        return got_any


class FileReplayStream(_BufferedStream):
    """
    Replays a WAV file at real-time pace through the same interface as MicStream.

    Used for M1 testing: there is no way to feed a live human voice into this
    pipeline from an automated/headless run, so recorded (or TTS-synthesized)
    speech is replayed with real wall-clock pacing to exercise the exact same
    poll()/tick() timing behavior a live mic session would produce.
    """

    def __init__(self, wav_path: str, vad: VADConfig = None):
        super().__init__(vad)
        import soundfile as sf

        data, sr = sf.read(wav_path, dtype="float32", always_2d=True)
        mono = data.mean(axis=1)
        if sr != TARGET_SR:
            n_out = int(round(len(mono) * TARGET_SR / sr))
            idx = np.linspace(0, len(mono) - 1, n_out)
            mono = np.interp(idx, np.arange(len(mono)), mono).astype(np.float32)
        self._source = mono.astype(np.float32)
        self._pos = 0
        self._frame_samples = int(TARGET_SR * FRAME_MS / 1000)
        self._t0 = None

    def start(self):
        self._t0 = time.perf_counter()

    def stop(self):
        pass

    def duration_s(self) -> float:
        return len(self._source) / TARGET_SR

    def poll(self) -> bool:
        """Release audio frames up to the amount of wall-clock time elapsed since start()."""
        if self._t0 is None:
            return False
        elapsed_samples = int((time.perf_counter() - self._t0) * TARGET_SR)
        got_any = False
        while self._pos < min(elapsed_samples, len(self._source)):
            end = min(self._pos + self._frame_samples, elapsed_samples, len(self._source))
            chunk = self._source[self._pos : end]
            self._pos = end
            got_any = True
            self._ingest(chunk, TARGET_SR)
        return got_any

    def is_exhausted(self) -> bool:
        return self._pos >= len(self._source)
