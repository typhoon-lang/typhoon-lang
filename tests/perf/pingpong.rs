use std::sync::mpsc::channel;

// Two threads pass one number back and forth 100,000 times.
fn main() {
    let (ping, ping_in) = channel::<i32>();
    let (pong, pong_in) = channel::<i32>();
    std::thread::spawn(move || {
        for _ in 0..100_000 {
            pong.send(ping_in.recv().unwrap() + 1).unwrap();
        }
    });
    let mut value = 0;
    for _ in 0..100_000 {
        ping.send(value).unwrap();
        value = pong_in.recv().unwrap();
    }
    assert_eq!(value, 100_000);
}
