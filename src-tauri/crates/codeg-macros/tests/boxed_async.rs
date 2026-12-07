use std::future::Future;
use std::pin::pin;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::task::{Context, Poll, Waker};

use codeg_macros::boxed_async;

fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = pin!(future);
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(value) = future.as_mut().poll(&mut cx) {
            return value;
        }
    }
}

fn assert_send<T: Send>(value: T) -> T {
    value
}

#[boxed_async]
async fn add(a: &u32, b: u32) -> u32 {
    a + b
}

/// Elided lifetimes inside a type and in a second argument get their own
/// names; a `mut` binding stays on the body.
#[boxed_async]
async fn join(mut parts: Vec<&str>, separator: &str) -> String {
    parts.push("end");
    parts.join(separator)
}

#[boxed_async]
async fn product((a, b): (u32, u32)) -> u32 {
    a * b
}

/// A named lifetime, and a lint level that the shell and the body both get.
#[allow(clippy::needless_lifetimes)]
#[boxed_async]
async fn longest<'a>(a: &'a str, b: &str) -> usize {
    a.len().max(b.len())
}

#[boxed_async]
async fn doubled(text: &str) -> Result<u32, std::num::ParseIntError> {
    let n: u32 = text.parse()?;
    Ok(n * 2)
}

#[boxed_async]
async fn flag(done: &AtomicBool) {
    done.store(true, Ordering::SeqCst);
}

#[boxed_async(?Send)]
async fn not_send(value: Rc<u32>) -> u32 {
    *value + 1
}

#[allow(clippy::too_many_arguments)]
#[boxed_async]
async fn many(a: u8, b: u8, c: u8, d: u8, e: u8, f: u8, g: u8, h: u8) -> u32 {
    [a, b, c, d, e, f, g, h].iter().map(|&x| u32::from(x)).sum()
}

struct Counter {
    total: Mutex<u32>,
}

impl Counter {
    #[boxed_async]
    async fn bump(&self, by: u32) -> u32 {
        let mut total = self.total.lock().unwrap();
        *total += by;
        *total
    }

    #[boxed_async]
    async fn into_total(self) -> u32 {
        self.total.into_inner().unwrap()
    }

    #[boxed_async]
    async fn bump_twice(&mut self, by: u32) -> u32 {
        *self.total.get_mut().unwrap() += by;
        self.bump(by).await
    }
}

#[test]
fn free_fns_keep_their_behavior_and_stay_send() {
    assert_eq!(block_on(assert_send(add(&2, 3))), 5);
    assert_eq!(block_on(assert_send(join(vec!["a", "b"], "-"))), "a-b-end");
    assert_eq!(block_on(product((6, 7))), 42);
    assert_eq!(block_on(longest("abc", "de")), 3);
    assert_eq!(block_on(doubled("21")), Ok(42));
    assert!(block_on(doubled("x")).is_err());
    let done = AtomicBool::new(false);
    block_on(flag(&done));
    assert!(done.load(Ordering::SeqCst));
    assert_eq!(block_on(not_send(Rc::new(1))), 2);
    assert_eq!(block_on(many(1, 2, 3, 4, 5, 6, 7, 8)), 36);
}

#[test]
fn methods_take_self_by_reference_and_by_value() {
    let mut counter = Counter {
        total: Mutex::new(0),
    };
    assert_eq!(block_on(assert_send(counter.bump(2))), 2);
    assert_eq!(block_on(counter.bump_twice(3)), 8);
    assert_eq!(block_on(counter.into_total()), 8);
}
