use std::future::Future;

/// `main` is a task too, as in Typhoon and Go: what `block_on` itself runs stays
/// outside the worker threads, and is slower to wake.
pub fn run(main: impl Future<Output = ()> + Send + 'static) {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async { tokio::spawn(main).await.unwrap() });
}
