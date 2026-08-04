"""
Rolling-window re-decode streaming layer (PRD §9.4).

We cannot use Qwen3-ASR's official streaming (vLLM-only, PRD §2.1), so this
re-implements the whisper_streaming LocalAgreement-N technique on top of the
offline transcribe() API: periodically re-decode a sliding window, commit the
token-level prefix that agrees across consecutive hypotheses, and hard-commit
on window overflow or a long VAD silence.
"""
import time
from dataclasses import dataclass, field
from typing import List, Optional

import numpy as np

from .asr_backend import ASRBackend

# Whisper's feature extractor STFT-pads by 200 samples on each side; anything shorter
# than that fails with a padding-size error. Give it real margin rather than decoding
# right at the edge -- this only matters for a few hundred ms right after a commit,
# before enough new audio has accumulated to be worth decoding anyway.
MIN_WINDOW_SAMPLES = int(0.2 * 16000)


@dataclass
class StreamingConfig:
    decode_interval_ms: float = 600
    max_window_s: float = 22.0
    silence_commit_ms: float = 700
    agreement_depth: int = 2  # LocalAgreement-2


@dataclass
class DecodeEvent:
    t: float
    decode_ms: float
    hyp: str
    agreed_len: int


class StreamingSession:
    def __init__(
        self,
        backend: ASRBackend,
        tokenizer,
        dictionary_context: str = "",
        language: Optional[str] = None,
        config: StreamingConfig = None,
    ):
        self.backend = backend
        self.tokenizer = tokenizer
        self.dictionary_context = dictionary_context
        self.language = language
        self.cfg = config or StreamingConfig()

        self.committed_text = ""  # permanent, never revised, across all windows
        self.window_committed_text = ""  # committed text emitted from the CURRENT window only
        self.hyp_window_history: List[str] = []
        self.window_start_sample = 0
        self.provisional_text = ""

        self._last_decode_t = 0.0
        self._decoding = False
        self.dropped_ticks = 0
        self.decode_count = 0
        self.first_partial_latency_ms: Optional[float] = None
        self._speech_onset_t: Optional[float] = None
        self.silence_ms = 0.0
        self.events: List[DecodeEvent] = []

    def notify_speech_onset(self, t: Optional[float] = None):
        if self._speech_onset_t is None:
            self._speech_onset_t = t if t is not None else time.perf_counter()

    def notify_silence_ms(self, ms: float):
        self.silence_ms = ms

    def due(self) -> bool:
        return (time.perf_counter() - self._last_decode_t) >= (self.cfg.decode_interval_ms / 1000)

    def tick(self, audio_buf: np.ndarray) -> bool:
        """Run one decode step if due and not already decoding. Returns True if a decode ran."""
        if not self.due():
            return False
        if self._decoding:
            self.dropped_ticks += 1
            return False

        window = audio_buf[self.window_start_sample :]
        if len(window) < MIN_WINDOW_SAMPLES:
            return False

        if len(window) / 16000.0 > self.cfg.max_window_s:
            self._commit_and_slide(window)
            window = audio_buf[self.window_start_sample :]
            if len(window) < MIN_WINDOW_SAMPLES:
                return False

        self._decoding = True
        t0 = time.perf_counter()
        try:
            result = self.backend.decode(window, context=self._build_context(), language=self.language)
        finally:
            self._decoding = False
        now = time.perf_counter()
        self._last_decode_t = now
        decode_ms = (now - t0) * 1000
        self.decode_count += 1

        hyp = result.text
        agreed = self._compute_agreement(hyp)

        if len(agreed) > len(self.window_committed_text):
            newly_committed = agreed[len(self.window_committed_text) :]
            self.window_committed_text = agreed
            self.committed_text += newly_committed

        self.provisional_text = hyp[len(agreed) :]

        if self.first_partial_latency_ms is None and self._speech_onset_t is not None and hyp:
            self.first_partial_latency_ms = (now - self._speech_onset_t) * 1000

        self.hyp_window_history.append(hyp)
        if len(self.hyp_window_history) > self.cfg.agreement_depth:
            self.hyp_window_history.pop(0)

        self.events.append(DecodeEvent(t=now, decode_ms=decode_ms, hyp=hyp, agreed_len=len(agreed)))

        if self.silence_ms >= self.cfg.silence_commit_ms:
            self._commit_and_slide(window, use_hyp=hyp)

        return True

    def finalize(self, open_tail_audio: np.ndarray) -> str:
        """
        Clean re-decode of the still-open tail window at hotkey release / session end (§9.4).

        NOT a full-session re-decode: every prior segment was already hard-committed via
        _commit_and_slide's clean decode, and its audio was freed from the buffer at that
        point (see StreamingSession.window_start_sample / the caller's buffer-trim loop).
        Re-decoding the whole session here would defeat that memory bound and get slower
        without limit as a dictation runs longer.
        """
        if len(open_tail_audio) < MIN_WINDOW_SAMPLES:
            return self.committed_text + self.provisional_text
        result = self.backend.decode(open_tail_audio, context=self._build_context(), language=self.language)
        remainder = result.text[len(self.window_committed_text) :]
        return self.committed_text + remainder

    def _compute_agreement(self, hyp: str) -> str:
        """Token-level longest-common-prefix over the last `agreement_depth` hypotheses."""
        history = self.hyp_window_history + [hyp]
        if len(history) < self.cfg.agreement_depth:
            return ""
        recent = history[-self.cfg.agreement_depth :]
        token_lists = [self.tokenizer.encode(h) for h in recent]
        min_len = min(len(t) for t in token_lists)
        agree_len = 0
        for i in range(min_len):
            tok = token_lists[0][i]
            if all(t[i] == tok for t in token_lists):
                agree_len += 1
            else:
                break
        if agree_len == 0:
            return ""
        agreed_ids = token_lists[0][:agree_len]
        return self.tokenizer.decode(agreed_ids, skip_special_tokens=True)

    def _build_context(self) -> str:
        tail = self.committed_text[-200:]
        if self.dictionary_context:
            return f"{self.dictionary_context}\n{tail}" if tail else self.dictionary_context
        return tail

    def _commit_and_slide(self, window: np.ndarray, use_hyp: Optional[str] = None):
        """Hard-commit the window's best-effort text and slide window_start forward past it."""
        if use_hyp is None:
            result = self.backend.decode(window, context=self._build_context(), language=self.language)
            use_hyp = result.text
        remainder = use_hyp[len(self.window_committed_text) :]
        self.committed_text += remainder
        self.window_start_sample += len(window)
        self.window_committed_text = ""
        self.hyp_window_history = []
        self.provisional_text = ""
        self.silence_ms = 0.0
