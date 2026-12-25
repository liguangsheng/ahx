//! 跟着一条命令的输出文件往下读，给界面看。

use crate::shell::accumulator::Decoder;
use std::{
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    path::Path,
};

/// 往前找一行的开头时最多看这么多字节，还没有就不按行了。
const LONGEST_LINE: u64 = 64 * 1024;

/// 从头跟着读，在跑的和已经结束的都行。文件一直开着，命令结束后被删掉也读得完。
pub struct Follow {
    file: File,
    /// 下次从第几个字节读起。
    at: u64,
    decoder: Decoder,
}

impl Follow {
    /// `path` 是输出写到的文件，登记处和会话的记录里都写着。
    pub fn open(path: &Path) -> io::Result<Self> {
        // 会话的记录可能是别处来的。打开一个管道会一直等下去。
        if !fs::metadata(path)?.is_file() {
            return Err(io::Error::other("not a regular file"));
        }
        Ok(Self {
            file: File::open(path)?,
            at: 0,
            decoder: Decoder::new(),
        })
    }

    /// 已经写出来、还没有读的有多少字节。
    pub fn unread(&self) -> io::Result<u64> {
        // 文件可能被别的程序截短过。
        Ok(self.file.metadata()?.len().saturating_sub(self.at))
    }

    /// 接着读，最多 `most` 字节；一个字断在末尾时，下次再给。
    pub fn read(&mut self, most: u64) -> io::Result<String> {
        let bytes = self.bytes(self.at, self.unread()?.min(most))?;
        self.at += bytes.len() as u64;
        Ok(self.decoder.decode(&bytes, true))
    }

    /// 没读的多于 `keep` 字节时跳到末尾附近，从一行的开头接着读。返回跳过了多少字节。
    pub fn skip(&mut self, keep: u64) -> io::Result<u64> {
        let Some(far) = self.unread()?.checked_sub(keep + 1) else {
            return Ok(0);
        };
        // 从前一个字节看起：它正好是换行时，后面的一行是完整的。
        let ahead = self.bytes(self.at + far, keep.min(LONGEST_LINE) + 1)?;
        let skipped = far + partial_line(&ahead) as u64;
        self.at += skipped;
        self.decoder = Decoder::new();
        Ok(skipped)
    }

    fn bytes(&mut self, from: u64, count: u64) -> io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        self.file.seek(SeekFrom::Start(from))?;
        (&mut self.file).take(count).read_to_end(&mut bytes)?;
        Ok(bytes)
    }
}

/// 从中间读起时，开头不完整的一行有多长；没有换行时，只去掉断开的那个字。
fn partial_line(bytes: &[u8]) -> usize {
    let newline = bytes.iter().position(|byte| *byte == b'\n');
    newline.map_or_else(
        || bytes.iter().take_while(|byte| *byte & 0xc0 == 0x80).count(),
        |at| at + 1,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    struct Log {
        file: tempfile::NamedTempFile,
        follow: Follow,
    }

    impl Log {
        fn new() -> Self {
            let file = tempfile::NamedTempFile::new().unwrap();
            let follow = Follow::open(file.path()).unwrap();
            Self { file, follow }
        }

        fn write(&mut self, bytes: impl AsRef<[u8]>) {
            self.file.write_all(bytes.as_ref()).unwrap();
        }

        /// 写进去，再读一次。
        fn after(&mut self, bytes: impl AsRef<[u8]>) -> String {
            self.write(bytes);
            self.follow.read(100).unwrap()
        }
    }

    #[test]
    fn it_gives_only_what_is_new() {
        let mut log = Log::new();
        assert_eq!(log.after(""), "");
        assert_eq!(log.after("one\ntw"), "one\ntw");
        assert_eq!(log.after("o\n"), "o\n");
        // 一个字分两次写完。
        let word = "字".as_bytes();
        assert_eq!(log.after(&word[..2]), "");
        assert_eq!(log.after(&word[2..]), "字");
        assert_eq!(log.after([0xff, b'\n']), "\u{fffd}\n");

        // 一次读不完的接着读，字断在哪里都行。
        log.write("一二三");
        let read = |log: &mut Log| (log.follow.read(4).unwrap(), log.follow.unread().unwrap());
        assert_eq!(read(&mut log), ("一".into(), 5));
        assert_eq!(read(&mut log), ("二".into(), 1));
        assert_eq!(read(&mut log), ("三".into(), 0));
        assert_eq!(read(&mut log), (String::new(), 0));
    }

    /// 来得太快时跳过中间的，从一行的开头接着给，跳过的都数得上。
    #[test]
    fn it_skips_ahead_when_too_much_is_waiting() {
        let mut log = Log::new();
        log.write("aaaa\nbbbb\ncccc\n");
        assert_eq!(log.follow.skip(9).unwrap(), 10);
        assert_eq!(log.after("dddd\n"), "cccc\ndddd\n");
        // 没有那么多时不跳。
        log.write("eeee\nffff\n");
        assert_eq!(log.follow.skip(10).unwrap(), 0);
        assert_eq!(log.after(""), "eeee\nffff\n");
        // 一行自己就更长时从中间起，不把一个字断开。
        log.write("长".repeat(6));
        assert_eq!(log.follow.skip(10).unwrap(), 9);
        assert_eq!(log.after(""), "长长长");
        // 读到半个字时跳走，剩下的那半个不会接到后面去。
        assert_eq!(log.after(&"字".as_bytes()[..1]), "");
        log.write("...\nnext\n");
        assert_eq!(log.follow.skip(5).unwrap(), 4);
        assert_eq!(log.after(""), "next\n");
    }

    #[test]
    fn a_deleted_file_can_still_be_read_to_its_end() {
        let mut log = Log::new();
        let path = log.file.path().to_owned();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(log.after("last words\n"), "last words\n");
        assert!(Follow::open(&path).is_err());
    }

    #[test]
    fn only_regular_files_are_opened() {
        let error = Follow::open(&std::env::temp_dir()).err().unwrap();
        assert_eq!(error.to_string(), "not a regular file");
    }

    #[test]
    fn a_shortened_file_gives_nothing_new() {
        let mut log = Log::new();
        log.after("one\ntwo\n");
        log.file.as_file().set_len(2).unwrap();
        assert_eq!(log.follow.skip(1).unwrap(), 0);
        assert_eq!(log.follow.read(100).unwrap(), "");
    }
}
