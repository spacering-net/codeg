//! `codeg-speech`: speech recognition as a process of its own, driven by
//! codeg over stdin and stdout (`codeg_protocol::speech`). It ends when its
//! stdin does. Its log lines go to stderr, and never hold audio or text.
//!
//! Built with the `engine` feature it is the real thing; without, the
//! stand-in the tests drive ([`fake`]).
//!
//! `codeg-speech --self-test --model <gguf> [--vad <gguf>] --wav <16 kHz mono
//! 16-bit wav> [--cpu]` recognises one file and prints the backend and the
//! text; anything but 0 means no text came out. Releases check themselves
//! with it.

#[cfg_attr(feature = "engine", allow(dead_code))]
mod fake;

#[cfg(any(test, feature = "engine"))]
mod cut;
#[cfg(feature = "engine")]
mod engine;
#[cfg(any(test, feature = "engine"))]
mod pace;
#[cfg(any(test, feature = "engine"))]
mod self_test;
#[cfg(any(test, feature = "engine"))]
mod serve;
#[cfg(any(test, feature = "engine"))]
mod text;

#[cfg(feature = "engine")]
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let ended = if args.is_empty() {
        engine::run(std::io::stdin(), std::io::stdout()).map_err(|e| e.to_string())
    } else {
        self_test::Options::parse(&args).and_then(|options| engine::self_test(&options))
    };
    if let Err(e) = &ended {
        eprintln!("codeg-speech: {e}");
    }
    engine::leave(ended.is_err().into())
}

#[cfg(not(feature = "engine"))]
fn main() {
    if std::env::args().len() > 1 {
        eprintln!("codeg-speech: this build has no engine");
        std::process::exit(2);
    }
    if let Err(e) = fake::run(std::io::stdin().lock(), std::io::stdout().lock()) {
        eprintln!("codeg-speech: {e}");
        std::process::exit(1);
    }
}
