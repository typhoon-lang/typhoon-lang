use tokio::sync::mpsc::{channel, Sender};

async fn produce(out: Sender<i32>) {
    for _ in 0..250_000 {
        out.send(1).await.unwrap();
    }
}

// 4 tasks send 250,000 messages each to one receiver.
fn main() {
    perf_tokio::run(async {
        let (out, mut messages) = channel(1024);
        for _ in 0..4 {
            tokio::spawn(produce(out.clone()));
        }
        let mut total = 0;
        while total < 1_000_000 {
            total += messages.recv().await.unwrap();
        }
    });
}
