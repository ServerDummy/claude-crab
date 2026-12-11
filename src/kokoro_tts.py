# Kokoro voice for the taskbar crab, same protocol as Piper: one line of text in on stdin, the path of a finished
# WAV out on stdout. The model stays loaded, so each sentence takes well under a second.
# Usage: python kokoro_tts.py <model.onnx> <voices.bin> <out_dir> [voice] [speed]
import os, re, sys, time
import soundfile as sf
from kokoro_onnx import Kokoro

model, voices, out = sys.argv[1], sys.argv[2], sys.argv[3]
voice = sys.argv[4] if len(sys.argv) > 4 else "am_puck"
speed = float(sys.argv[5]) if len(sys.argv) > 5 else 1.12  # a little brisk: upbeat
os.makedirs(out, exist_ok=True)
k = Kokoro(model, voices)
k.create("Ready.", voice=voice, speed=speed, lang="en-us")  # warm up so the first real sentence is quick
n = 0
for line in sys.stdin:
    text = re.sub(r"\[(laugh|chuckle|sigh|gasp)\]", "", line).strip()  # sound tags are for the expressive voice
    if not text:
        continue
    try:
        samples, rate = k.create(text, voice=voice, speed=speed, lang="en-us")
    except Exception as e:  # one bad sentence mustn't kill the voice; keep the line count in step
        print(f"kokoro: {e}", file=sys.stderr, flush=True)
        samples, rate = [0.0] * 2400, 24000
    n += 1
    path = os.path.join(out, f"k{os.getpid()}-{int(time.time() * 1000)}-{n}.wav")
    sf.write(path, samples, rate, subtype="PCM_16")
    print(path, flush=True)
