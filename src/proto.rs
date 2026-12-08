//! Messages between the client and `afar-cli agent`: one JSON object per line over ssh stdio.

use std::io::{self, Write};

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Debug, PartialEq)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ToAgent {
    Open {
        id: usize,
        rows: u16,
        cols: u16,
    },
    Input {
        id: usize,
        #[serde(with = "b64")]
        data: Vec<u8>,
    },
    Resize {
        id: usize,
        rows: u16,
        cols: u16,
    },
    Close {
        id: usize,
    },
    /// List a directory. An empty `path` means the remote home directory.
    ListDir {
        req: usize,
        path: String,
    },
    /// Start reporting listening TCP ports (`Ports`, sent on every change).
    WatchPorts,
    /// Like `Open`, but runs `$VISUAL`/`$EDITOR` (default `vi`) on `path` instead of a shell.
    Edit {
        id: usize,
        rows: u16,
        cols: u16,
        path: String,
    },
    /// Read a text file for viewing. Answered with `FileData` or `FileError`.
    ReadFile {
        req: usize,
        path: String,
    },
}

#[derive(Serialize, Deserialize, Debug, PartialEq)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum FromAgent {
    Hello {
        version: String,
        os: String,
        arch: String,
    },
    Data {
        id: usize,
        #[serde(with = "b64")]
        data: Vec<u8>,
    },
    Exit {
        id: usize,
        code: u32,
    },
    /// Reply to `ListDir`. `path` is absolute; entries are sorted directories first, then by name.
    DirEntries {
        req: usize,
        path: String,
        entries: Vec<Entry>,
    },
    Error {
        req: usize,
        msg: String,
    },
    /// Listening TCP ports on the remote, sorted. Sent after `WatchPorts` and whenever the set changes.
    Ports {
        ports: Vec<u16>,
    },
    /// Reply to `ReadFile`: the file as text (invalid UTF-8 replaced).
    FileData {
        req: usize,
        path: String,
        text: String,
    },
    /// `ReadFile` failed: missing, unreadable, binary or too large.
    FileError {
        req: usize,
        path: String,
        msg: String,
    },
}

#[derive(Serialize, Deserialize, Debug, PartialEq, Clone)]
pub struct Entry {
    pub name: String,
    pub dir: bool,
}

// ponytail: base64-in-JSON adds about 33% to PTY traffic; switch to length-prefixed binary frames if it shows up.
pub fn write_line<W: Write, T: Serialize>(w: &mut W, msg: &T) -> io::Result<()> {
    let mut buf = serde_json::to_vec(msg)?;
    buf.push(b'\n');
    w.write_all(&buf)?;
    w.flush()
}

mod b64 {
    use base64::{Engine, engine::general_purpose::STANDARD};

    pub fn serialize<S: serde::Serializer>(v: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&STANDARD.encode(v))
    }

    pub fn deserialize<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let s: String = serde::Deserialize::deserialize(d)?;
        STANDARD.decode(s).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let mut out = vec![];
        write_line(&mut out, &ToAgent::Input { id: 7, data: vec![0, 255, b'\n'] }).unwrap();
        assert_eq!(out.iter().filter(|&&b| b == b'\n').count(), 1, "exactly one newline, at the end");
        let back: ToAgent = serde_json::from_slice(&out).unwrap();
        assert_eq!(back, ToAgent::Input { id: 7, data: vec![0, 255, b'\n'] });
    }

    /// The wire format is shared by different client and agent builds: changing it breaks installed agents.
    #[test]
    fn wire_format_is_stable() {
        let j = |m: &FromAgent| serde_json::to_string(m).unwrap();
        assert_eq!(j(&FromAgent::Exit { id: 1, code: 0 }), r#"{"t":"exit","id":1,"code":0}"#);
        assert_eq!(j(&FromAgent::Data { id: 2, data: b"hi".to_vec() }), r#"{"t":"data","id":2,"data":"aGk="}"#);
        let open: ToAgent = serde_json::from_str(r#"{"t":"open","id":3,"rows":24,"cols":80}"#).unwrap();
        assert_eq!(open, ToAgent::Open { id: 3, rows: 24, cols: 80 });
        assert!(serde_json::from_str::<ToAgent>(r#"{"t":"input","id":1,"data":"!!"}"#).is_err(), "bad base64");
        assert!(serde_json::from_str::<ToAgent>(r#"{"t":"nope"}"#).is_err(), "unknown tag");
    }

    #[test]
    fn ports_wire_format() {
        assert_eq!(serde_json::to_string(&ToAgent::WatchPorts).unwrap(), r#"{"t":"watch_ports"}"#);
        let p: FromAgent = serde_json::from_str(r#"{"t":"ports","ports":[22,3000]}"#).unwrap();
        assert_eq!(p, FromAgent::Ports { ports: vec![22, 3000] });
    }

    #[test]
    fn read_file_wire_format() {
        let r = serde_json::to_string(&ToAgent::ReadFile { req: 1, path: "/a".into() }).unwrap();
        assert_eq!(r, r#"{"t":"read_file","req":1,"path":"/a"}"#);
        let d: FromAgent = serde_json::from_str(r#"{"t":"file_data","req":1,"path":"/a","text":"hi"}"#).unwrap();
        assert_eq!(d, FromAgent::FileData { req: 1, path: "/a".into(), text: "hi".into() });
        let e: FromAgent = serde_json::from_str(r#"{"t":"file_error","req":1,"path":"/a","msg":"no"}"#).unwrap();
        assert_eq!(e, FromAgent::FileError { req: 1, path: "/a".into(), msg: "no".into() });
    }

    #[test]
    fn files_wire_format() {
        let t = |m: &ToAgent| serde_json::to_string(m).unwrap();
        assert_eq!(t(&ToAgent::ListDir { req: 1, path: "".into() }), r#"{"t":"list_dir","req":1,"path":""}"#);
        assert_eq!(
            t(&ToAgent::Edit { id: 2, rows: 3, cols: 4, path: "/a".into() }),
            r#"{"t":"edit","id":2,"rows":3,"cols":4,"path":"/a"}"#
        );
        let d: FromAgent =
            serde_json::from_str(r#"{"t":"dir_entries","req":1,"path":"/h","entries":[{"name":"x","dir":true}]}"#)
                .unwrap();
        assert_eq!(
            d,
            FromAgent::DirEntries { req: 1, path: "/h".into(), entries: vec![Entry { name: "x".into(), dir: true }] }
        );
    }
}
