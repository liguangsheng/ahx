//! 测试用的本机网站和接口。

use serde_json::Value;
use std::{
    io::{BufRead, BufReader, Read, Write},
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

/// 收到的一次请求。
pub(crate) struct Posted {
    /// 请求行和各个头，全部小写。
    pub(crate) head: String,
    pub(crate) body: Value,
}

/// 按先后各回一次状态和 JSON，状态为空时不回就断开；之后的一直不回。记下收到的请求。
pub(crate) fn answer(replies: Vec<(&'static str, Value)>) -> (String, Arc<Mutex<Vec<Posted>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let posted = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&posted);
    thread::spawn(move || {
        let mut replies = replies.into_iter();
        let mut held = Vec::new();
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let lines = reader.by_ref().lines().map_while(Result::ok);
            let head: Vec<_> = lines.take_while(|line| !line.is_empty()).collect();
            let head = head.join("\n").to_ascii_lowercase();
            let length = head.split("content-length: ").nth(1).unwrap();
            let length = length.lines().next().unwrap().parse().unwrap();
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let body = serde_json::from_slice(&body).unwrap();
            seen.lock().unwrap().push(Posted { head, body });
            match replies.next() {
                Some(("", _)) => {}
                Some((status, reply)) => {
                    send(&mut stream, status, "", reply.to_string().as_bytes());
                }
                None => held.push(stream),
            }
        }
    });
    (format!("http://127.0.0.1:{port}/search"), posted)
}
