use std::sync::mpsc::{channel, Sender};

fn produce(out: Sender<i32>) {
    for _ in 0..250_000 {
        out.send(1).unwrap();
    }
}

// 4 threads send 250,000 messages each to one receiver.
fn main() {
    let (out, messages) = channel();
    for _ in 0..4 {
        let out = out.clone();
        std::thread::spawn(move || produce(out));
    }
    let mut total = 0;
    while total < 1_000_000 {
        total += messages.recv().unwrap();
    }
}
