// Counts the primes below 20,000,000 with a sieve built one element at a time.
fn main() {
    let mut composite = Vec::new();
    for _ in 0..20_000_000 {
        composite.push(false);
    }
    let mut primes = 0;
    for n in 2..20_000_000 {
        if !composite[n] {
            primes += 1;
            let mut m = n + n;
            while m < 20_000_000 {
                composite[m] = true;
                m += n;
            }
        }
    }
    assert_eq!(primes, 1_270_607);
}
