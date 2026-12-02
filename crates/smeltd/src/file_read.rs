//! `op=file_read`：把一段文件的原始字节直接写回连接（协议见
//! [`smelt_runtime_client::protocol::files::FileReadRequest`]）。下载大文件用，
//! 比控制方法 `fs.read` 省掉 base64 和每段的一来一回。

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

use smelt_core::fs_ops::modified_of;
use smelt_runtime_client::protocol::files::{FileReadReply, FileReadRequest};
use smelt_runtime_client::protocol::write_json_line;

use super::ClientSocket;

pub(crate) fn handle_file_read<C: ClientSocket>(mut conn: C, payload: &serde_json::Value) {
    let reply = |conn: &mut C, error: String| {
        let _ = write_json_line(
            conn,
            &FileReadReply {
                error: Some(error),
                ..FileReadReply::default()
            },
        );
    };
    let request: FileReadRequest = match serde_json::from_value(payload.clone()) {
        Ok(request) => request,
        Err(error) => return reply(&mut conn, error.to_string()),
    };
    if !Path::new(&request.path).is_absolute() {
        return reply(&mut conn, format!("not an absolute path: {}", request.path));
    }
    // 先看是不是文件再打开：Windows 上打开目录直接报「拒绝访问」。
    let meta = match std::fs::metadata(&request.path) {
        Ok(meta) => meta,
        Err(error) => return reply(&mut conn, format!("{}: {error}", request.path)),
    };
    let is_file = meta.is_file();
    let mut file = if is_file {
        match File::open(&request.path) {
            Ok(file) => Some(file),
            Err(error) => return reply(&mut conn, format!("{}: {error}", request.path)),
        }
    } else {
        None
    };
    let size = if is_file { meta.len() } else { 0 };
    if write_json_line(
        &mut conn,
        &FileReadReply {
            ok: true,
            size,
            modified: modified_of(&meta),
            is_file,
            error: None,
        },
    )
    .is_err()
    {
        return;
    }
    let length = request.length.min(size.saturating_sub(request.offset));
    if let (Some(file), true) = (file.as_mut(), length > 0) {
        let _ = send_range(file, request.offset, length, &mut conn);
    }
}

/// 从 `offset` 起原样写 `length` 字节。文件中途变短就少写，客户端按收到的长度认出来。
fn send_range(file: &mut File, offset: u64, length: u64, out: &mut impl Write) -> io::Result<()> {
    file.seek(SeekFrom::Start(offset))?;
    io::copy(&mut file.take(length), out)?;
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use smelt_runtime_client::RuntimeStream;
    use std::io::{BufRead, BufReader};

    fn run(payload: serde_json::Value) -> (FileReadReply, Vec<u8>) {
        let (client, server) = RuntimeStream::pair().unwrap();
        let handle = std::thread::spawn(move || handle_file_read(server, &payload));
        let mut reader = BufReader::new(client);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let mut rest = Vec::new();
        reader.read_to_end(&mut rest).unwrap();
        handle.join().unwrap();
        (serde_json::from_str(&line).unwrap(), rest)
    }

    #[test]
    fn sends_the_requested_range_raw_after_one_reply_line() {
        let dir = std::env::temp_dir().join(format!("smeltd-file-read-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.bin");
        let bytes: Vec<u8> = (0..=255u8).cycle().take(10_000).collect();
        std::fs::write(&path, &bytes).unwrap();
        let p = path.to_str().unwrap();

        let (reply, rest) = run(serde_json::json!({ "path": p, "offset": 100, "length": 5000 }));
        assert!(reply.ok && reply.is_file);
        assert_eq!(reply.size, 10_000);
        assert!(reply.modified.is_some());
        assert_eq!(rest, bytes[100..5100]);

        // 超过末尾就到末尾为止；length 0 只问长度。
        let (_, rest) = run(serde_json::json!({ "path": p, "offset": 9000, "length": 5000 }));
        assert_eq!(rest, bytes[9000..]);
        let (reply, rest) = run(serde_json::json!({ "path": p }));
        assert_eq!((reply.size, rest.len()), (10_000, 0));

        // 目录：回执说不是文件，不发字节。
        let (reply, rest) = run(serde_json::json!({ "path": dir.to_str().unwrap(), "length": 10 }));
        assert!(reply.ok && !reply.is_file);
        assert!(rest.is_empty());

        // 相对路径、不存在的文件：报错。
        let (reply, _) = run(serde_json::json!({ "path": "a.bin" }));
        assert!(!reply.ok && reply.error.is_some());
        let (reply, _) = run(serde_json::json!({ "path": dir.join("nope").to_str().unwrap() }));
        assert!(!reply.ok && reply.error.is_some());
        let _ = std::fs::remove_dir_all(dir);
    }
}
