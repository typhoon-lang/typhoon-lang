use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};

fn serve(mut socket: TcpStream) -> std::io::Result<()> {
    socket.set_nodelay(true)?;
    let mut buf = [0; 4096];
    loop {
        let n = socket.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        socket.write_all(&buf[..n])?;
    }
}

// Sends every byte back. One thread per connection.
fn main() {
    let listener = TcpListener::bind("127.0.0.1:28480").unwrap();
    for socket in listener.incoming() {
        let socket = socket.unwrap();
        std::thread::spawn(move || serve(socket));
    }
}
