fn fib(n: i32) -> i32 {
    if n < 2 {
        return n;
    }
    fib(n - 1) + fib(n - 2)
}

// 126 million function calls.
fn main() {
    assert_eq!(fib(std::hint::black_box(38)), 39088169);
}
