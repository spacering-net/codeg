# Voice input: third-party notices

Codeg's voice input is built with, or downloads, the following works.

## In the speech recognition program (`codeg-speech`)

| Work | License | Copyright |
|---|---|---|
| [transcribe.cpp](https://github.com/handy-computer/transcribe.cpp) 0.6.0 | MIT | Copyright (c) 2026 The transcribe.cpp authors |
| [ggml](https://github.com/ggml-org/ggml) | MIT | Copyright (c) 2023-2026 The ggml authors |
| [Silero VAD](https://github.com/snakers4/silero-vad) | MIT | Copyright (c) 2020-present Silero Team |
| [miniz](https://github.com/richgel999/miniz) | MIT | Copyright 2013-2014 RAD Game Tools and Valve Software; Copyright 2010-2014 Rich Geldreich and Tenacious Software LLC |

## In Codeg's window

| Work | License | Copyright |
|---|---|---|
| [Orca](https://github.com/stablyai/orca): parts of these files are adapted from it: `src/lib/voice/capture/devices.ts` (`matchMicrophone`), `src/lib/voice/capture/microphone.ts` (recovering a lost microphone), `src/lib/voice/capture/resampler.ts` (`Resampler`), `src/lib/voice/text/common-words.ts`, `src/lib/voice/text/fillers.ts`, `src/lib/voice/text/near-miss.ts`, `src/lib/voice/text/terms.ts`, `src/lib/voice/text/word-filter.ts`, `src-tauri/crates/codeg-core/src/voice/cloud/mod.rs` (the request's fields and its second try), `src-tauri/crates/codeg-work/src/voice_polish/prompt.rs` (the rules in the prompt) | MIT | Copyright (c) 2026 Lovecast Inc. |
| [T3 Code](https://github.com/pingdotgg/t3code): parts of these files are adapted from it: `src/components/chat/composer/voice/waveform.tsx`, `src/lib/voice/shortcut.ts` (the hold and tap rules), `src/lib/voice/text/terms.ts` (a term's own spelling beats another's "heard as"), `src/lib/voice/text/fillers.test.ts` and `src/lib/voice/text/terms.test.ts` (test cases), `src-tauri/crates/codeg-work/src/voice_polish/prompt.rs` (the rules in the prompt) | MIT | Copyright (c) 2026 T3 Tools Inc. |
| [opencc-js](https://github.com/nk2028/opencc-js): Simplified and Traditional Chinese | MIT | Copyright (c) 2020-2021 The nk2028 Project |
| Dictionaries of [OpenCC](https://github.com/BYVoid/OpenCC), in opencc-js | [Apache 2.0](https://www.apache.org/licenses/LICENSE-2.0) | Copyright (c) Carbo Kuo and contributors |

## Models

Not part of Codeg. The one chosen in the settings is downloaded, unchanged,
from [handy-computer on Hugging Face](https://huggingface.co/handy-computer),
which converted them to GGUF.

| Model | By | License |
|---|---|---|
| Cohere Transcribe 2 Nano | Cohere | [Apache 2.0](https://www.apache.org/licenses/LICENSE-2.0) |
| Qwen3-ASR 0.6B | Alibaba Cloud, Qwen team | [Apache 2.0](https://www.apache.org/licenses/LICENSE-2.0) |
| SenseVoice Small | FunASR, Alibaba Group | [FunASR Model License](https://github.com/modelscope/FunASR/blob/main/MODEL_LICENSE) |
| Silero VAD 6.2 | Silero Team | MIT |

## The MIT License

For each work under it above, with its copyright line:

> Permission is hereby granted, free of charge, to any person obtaining a copy
> of this software and associated documentation files (the "Software"), to deal
> in the Software without restriction, including without limitation the rights
> to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
> copies of the Software, and to permit persons to whom the Software is
> furnished to do so, subject to the following conditions:
>
> The above copyright notice and this permission notice shall be included in all
> copies or substantial portions of the Software.
>
> THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
> IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
> FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
> AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
> LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
> OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
> SOFTWARE.
