# The crab's voice, same protocol as Piper: one line of text in on stdin, the path of a finished WAV out on stdout.
# Plugged in with the NVIDIA GPU awake: Chatterbox Turbo (natural, does [laugh] [chuckle] [sigh]). On battery, or with
# the GPU off: Kokoro on the CPU, and Chatterbox is unloaded so the GPU can sleep. Checked before every sentence.
# Usage: python voice_tts.py <kokoro.onnx> <voices.bin> <out_dir> [kokoro voice] [speed]
import ctypes, os, re, sys, time
import numpy as np
import soundfile as sf
from kokoro_onnx import Kokoro

model, voices, out = sys.argv[1], sys.argv[2], sys.argv[3]
voice = sys.argv[4] if len(sys.argv) > 4 else "am_puck"
speed = float(sys.argv[5]) if len(sys.argv) > 5 else 1.12
os.makedirs(out, exist_ok=True)
TAG = re.compile(r"\[(laugh|chuckle|sigh|gasp)\]")


class Power(ctypes.Structure):
    _fields_ = [("ac", ctypes.c_ubyte), ("flag", ctypes.c_ubyte), ("pct", ctypes.c_ubyte), ("saver", ctypes.c_ubyte),
                ("life", ctypes.c_ulong), ("full", ctypes.c_ulong)]


def plugged_in():
    p = Power()
    return bool(ctypes.windll.kernel32.GetSystemPowerStatus(ctypes.byref(p))) and p.ac == 1


def log(msg):
    print(f"voice: {msg}", file=sys.stderr, flush=True)


kokoro = Kokoro(model, voices)
kokoro.create("Ready.", voice=voice, speed=speed, lang="en-us")  # warm up
turbo, turbo_failed_at, ref = None, 0.0, os.path.join(out, "ref-male.wav")


def load_turbo():
    """Chatterbox on the GPU, or None. A failure waits 10 minutes before the next try."""
    global turbo, turbo_failed_at
    if turbo is not None or time.time() - turbo_failed_at < 600:
        return turbo
    try:
        import torch
        if not torch.cuda.is_available():  # GPU off (Eco mode / iGPU only)
            turbo_failed_at = time.time()
            return None
        import librosa
        if not getattr(librosa, "_crab_f32", False):  # newer librosa/numpy hand back float64; Chatterbox wants float32
            load, resample = librosa.load, librosa.resample
            librosa.load = lambda *a, **k: (lambda r: (r[0].astype(np.float32), r[1]))(load(*a, **k))
            librosa.resample = lambda *a, **k: resample(*a, **k).astype(np.float32)
            librosa._crab_f32 = True
        from chatterbox.tts_turbo import ChatterboxTurboTTS
        if not os.path.exists(ref):  # the voice to imitate: ~10 s of Kokoro's male voice
            s, r = kokoro.create("Hey! Alright, so here's the thing. I checked it, and honestly? It's way better than "
                                 "I expected. Give me a second and I'll sort the rest out for you.",
                                 voice=voice, speed=1.0, lang="en-us")
            sf.write(ref, s, r, subtype="PCM_16")
        t = time.time()
        turbo = ChatterboxTurboTTS.from_pretrained(device="cuda")
        turbo.prepare_conditionals(ref)  # once: analysing the voice per sentence costs ~2 s
        turbo.generate("Ready.")
        log(f"chatterbox loaded in {time.time() - t:.1f}s")
    except Exception as e:
        log(f"chatterbox unavailable: {e}")
        turbo, turbo_failed_at = None, time.time()
    return turbo


def unload_turbo():
    global turbo
    if turbo is not None:
        import torch
        turbo = None
        torch.cuda.empty_cache()
        log("on battery: chatterbox unloaded")


def speak(text):
    if plugged_in() and load_turbo() is not None:
        try:
            wav = turbo.generate(text)
            return wav.squeeze().detach().cpu().numpy(), turbo.sr
        except Exception as e:
            log(f"chatterbox failed, using kokoro: {e}")
    else:
        unload_turbo()
    plain = TAG.sub("", text).strip()  # Kokoro would read "[laugh]" out
    if not plain:
        return np.zeros(2400, dtype=np.float32), 24000
    return kokoro.create(plain, voice=voice, speed=speed, lang="en-us")


n = 0
for line in sys.stdin:
    text = line.strip()
    if not text:
        continue
    try:
        samples, rate = speak(text)
    except Exception as e:  # one bad sentence mustn't kill the voice; keep the line count in step
        log(str(e))
        samples, rate = np.zeros(2400, dtype=np.float32), 24000
    n += 1
    path = os.path.join(out, f"v{os.getpid()}-{int(time.time() * 1000)}-{n}.wav")
    sf.write(path, samples, rate, subtype="PCM_16")
    print(path, flush=True)
