//! 测试用的本机网站。

use std::{
    io::{BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    sync::{Arc, Mutex},
    thread,
};

/// 每条路径回什么；记下收到的请求头。
pub(crate) fn serve(answer: fn(&str, &mut TcpStream)) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let heads = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&heads);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let head = lines.by_ref().map_while(Result::ok);
            let head: Vec<_> = head.take_while(|line| !line.is_empty()).collect();
            let path = head[0].split(' ').nth(1).unwrap().to_owned();
            seen.lock()
                .unwrap()
                .push(head.join("\n").to_ascii_lowercase());
            answer(&path, &mut stream);
        }
    });
    (format!("http://127.0.0.1:{port}"), heads)
}

pub(crate) fn send(stream: &mut TcpStream, status: &str, headers: &str, body: &[u8]) {
    let length = body.len();
    let head = format!(
        "HTTP/1.1 {status}\r\nconnection: close\r\ncontent-length: {length}\r\n{headers}\r\n"
    );
    // 对方看够了就会断开，后面的写不进去。
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
}
