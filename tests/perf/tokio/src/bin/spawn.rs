use tokio::sync::mpsc::channel;

// 100 rounds of starting 500 tasks and waiting for all of them.
fn main() {
    perf_tokio::run(async {
        let (done, mut results) = channel::<i32>(500);
        let mut total = 0;
        for _ in 0..100 {
            for _ in 0..500 {
                let done = done.clone();
                tokio::spawn(async move { done.send(1).await.unwrap() });
            }
            for _ in 0..500 {
                total += results.recv().await.unwrap();
            }
        }
        assert_eq!(total, 50_000);
    });
}
