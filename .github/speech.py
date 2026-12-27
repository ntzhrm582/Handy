"""Makes speech with known text for testing the local model: one real clip
from Qwen3-ASR's own examples, and sentences read by an offline voice."""

import subprocess
import sys
import tarfile
import urllib.request
import wave
from pathlib import Path

subprocess.check_call([sys.executable, "-m", "pip", "install", "-q", "sherpa-onnx", "numpy"])
import numpy as np
import sherpa_onnx

SENTENCES = {
    "chinese": "我昨天下午去了一趟超市，买了牛奶、面包和一些水果，回来的路上还遇到了老同学。",
    "mixed": "这个 project 的 deadline 是下周五，你先把 email 发给客户。",
    "long": "语音输入最重要的是稳定，不能说了很多话，最后只出来一点点。"
    "每次停顿的时候，软件应该马上把刚才那句话打出来，而且一个字都不能少。",
}
CLIP = "https://qianwen-res.oss-cn-beijing.aliyuncs.com/Qwen3-ASR-Repo/asr_zh.wav"
VOICE = "https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models/vits-melo-tts-zh_en.tar.bz2"

folder = Path(sys.argv[1])
folder.mkdir(parents=True, exist_ok=True)


def save(name, samples, rate, text):
    count = int(len(samples) * 16000 / rate)
    samples = np.interp(np.arange(count) * rate / 16000, np.arange(len(samples)), samples)
    with wave.open(str(folder / f"{name}.wav"), "wb") as out:
        out.setnchannels(1)
        out.setsampwidth(2)
        out.setframerate(16000)
        out.writeframes((np.clip(samples, -1, 1) * 32767).astype("<i2").tobytes())
    (folder / f"{name}.txt").write_text(text, encoding="utf-8")


clip, _ = urllib.request.urlretrieve(CLIP)
with wave.open(clip) as source:
    audio = np.frombuffer(source.readframes(source.getnframes()), "<i2") / 32768
    audio = audio.reshape(-1, source.getnchannels()).mean(axis=1)
    save("real", audio, source.getframerate(), "甚至出现交易几乎停滞的情况。")

archive, _ = urllib.request.urlretrieve(VOICE)
tarfile.open(archive).extractall(folder.parent, filter="data")
voice = folder.parent / "vits-melo-tts-zh_en"
speaker = sherpa_onnx.OfflineTts(
    sherpa_onnx.OfflineTtsConfig(
        model=sherpa_onnx.OfflineTtsModelConfig(
            vits=sherpa_onnx.OfflineTtsVitsModelConfig(
                model=str(voice / "model.onnx"),
                lexicon=str(voice / "lexicon.txt"),
                tokens=str(voice / "tokens.txt"),
            ),
            num_threads=4,
        ),
        rule_fsts=f"{voice / 'number.fst'}",
    )
)
for name, text in SENTENCES.items():
    audio = speaker.generate(text)
    save(name, np.array(audio.samples), audio.sample_rate, text)
print(*sorted(p.name for p in folder.iterdir()))
