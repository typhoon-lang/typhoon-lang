use tokio::sync::mpsc::channel;

// Two tasks pass one number back and forth 100,000 times.
fn main() {
    perf_tokio::run(async {
        let (ping, mut ping_in) = channel::<i32>(1);
        let (pong, mut pong_in) = channel::<i32>(1);
        tokio::spawn(async move {
            for _ in 0..100_000 {
                pong.send(ping_in.recv().await.unwrap() + 1).await.unwrap();
            }
        });
        let mut value = 0;
        for _ in 0..100_000 {
            ping.send(value).await.unwrap();
            value = pong_in.recv().await.unwrap();
        }
        assert_eq!(value, 100_000);
    });
}
