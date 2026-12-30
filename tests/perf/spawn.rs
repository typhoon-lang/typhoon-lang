use std::sync::mpsc::channel;

// 100 rounds of starting 500 threads and waiting for all of them.
fn main() {
    let (done, results) = channel::<i32>();
    let mut total = 0;
    for _ in 0..100 {
        for _ in 0..500 {
            let done = done.clone();
            std::thread::spawn(move || done.send(1).unwrap());
        }
        for _ in 0..500 {
            total += results.recv().unwrap();
        }
    }
    assert_eq!(total, 50_000);
}
