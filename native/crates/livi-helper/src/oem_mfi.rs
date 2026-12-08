// SPDX-FileCopyrightText: 2026 The SCOURGE Project contributors
// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms: see the repository NOTICE and the LIVI attribution.

//! Client for the SCOURGE OEM MFi bridge.
//!
//! The bridge is a separate, hash-gated process that owns the vendor provider.
//! This client speaks the same bounded binary protocol as `iap2-mfi`'s server:
//! one opcode, an optional length-prefixed payload, and a status/length/data
//! reply. It never loads the vendor library itself.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use iap2_mfi::{AuthCoprocessor, CHALLENGE_MAX, CHALLENGE_MIN, MfiError};

const OP_GET_CERT: u8 = 0x01;
const OP_SIGN: u8 = 0x02;
const OP_PROTOCOL_MAJOR: u8 = 0x03;
const MAX_REPLY: usize = 4096;
const TIMEOUT: Duration = Duration::from_secs(5);

pub struct OemCoprocessor {
    path: PathBuf,
    stream: Option<UnixStream>,
    protocol_major: Option<u8>,
}

impl OemCoprocessor {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            stream: None,
            protocol_major: None,
        }
    }

    fn connect(&mut self) -> Result<&mut UnixStream, MfiError> {
        if self.stream.is_none() {
            let stream = UnixStream::connect(&self.path).map_err(|e| {
                MfiError::Io(format!("connect {}: {e}", self.path.display()))
            })?;
            stream
                .set_read_timeout(Some(TIMEOUT))
                .map_err(|e| MfiError::Io(format!("read timeout: {e}")))?;
            stream
                .set_write_timeout(Some(TIMEOUT))
                .map_err(|e| MfiError::Io(format!("write timeout: {e}")))?;
            self.stream = Some(stream);
        }
        Ok(self.stream.as_mut().expect("just connected"))
    }

    fn exchange(&mut self, request: &[u8]) -> Result<Vec<u8>, MfiError> {
        let result = self.exchange_once(request);
        if result.is_err() {
            self.stream = None;
        }
        result
    }

    fn exchange_once(&mut self, request: &[u8]) -> Result<Vec<u8>, MfiError> {
        let stream = self.connect()?;
        stream
            .write_all(request)
            .map_err(|e| MfiError::Io(format!("write: {e}")))?;
        let mut header = [0u8; 3];
        stream
            .read_exact(&mut header)
            .map_err(|e| MfiError::Io(format!("read header: {e}")))?;
        let status = header[0];
        let len = usize::from(header[1]) << 8 | usize::from(header[2]);
        if len > MAX_REPLY {
            return Err(MfiError::Io("reply exceeds the client limit".into()));
        }
        let mut data = vec![0u8; len];
        if len > 0 {
            stream
                .read_exact(&mut data)
                .map_err(|e| MfiError::Io(format!("read body: {e}")))?;
        }
        if status != 0 {
            return Err(MfiError::Io(format!("provider refused (status {status})")));
        }
        Ok(data)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl AuthCoprocessor for OemCoprocessor {
    fn protocol_major(&mut self) -> Result<u8, MfiError> {
        if let Some(major) = self.protocol_major {
            return Ok(major);
        }
        let data = self.exchange(&[OP_PROTOCOL_MAJOR])?;
        let major = *data
            .first()
            .ok_or_else(|| MfiError::Io("empty protocol major".into()))?;
        if major != 2 && major != 3 {
            return Err(MfiError::Io(format!("unexpected protocol major {major}")));
        }
        self.protocol_major = Some(major);
        Ok(major)
    }

    fn read_certificate(&mut self) -> Result<Vec<u8>, MfiError> {
        self.exchange(&[OP_GET_CERT])
    }

    fn generate_challenge_response(&mut self, challenge: &[u8]) -> Result<Vec<u8>, MfiError> {
        if !(CHALLENGE_MIN..=CHALLENGE_MAX).contains(&challenge.len()) {
            return Err(MfiError::ChallengeSize(challenge.len()));
        }
        let mut request = Vec::with_capacity(3 + challenge.len());
        request.push(OP_SIGN);
        request.push((challenge.len() >> 8) as u8);
        request.push(challenge.len() as u8);
        request.extend_from_slice(challenge);
        self.exchange(&request)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use std::sync::mpsc;

    fn read_request(stream: &mut UnixStream) -> Vec<u8> {
        let mut request = Vec::new();
        let mut byte = [0u8; 1];
        stream.read_exact(&mut byte).unwrap();
        request.push(byte[0]);
        if byte[0] == OP_SIGN {
            let mut len = [0u8; 2];
            stream.read_exact(&mut len).unwrap();
            let n = usize::from(len[0]) << 8 | usize::from(len[1]);
            let mut body = vec![0u8; n];
            stream.read_exact(&mut body).unwrap();
            request.extend_from_slice(&len);
            request.extend_from_slice(&body);
        }
        request
    }

    fn shared_server(path: PathBuf, replies: Vec<Vec<u8>>, seen: mpsc::Sender<Vec<u8>>) {
        let listener = UnixListener::bind(&path).unwrap();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            for reply in replies {
                seen.send(read_request(&mut stream)).unwrap();
                stream.write_all(&reply).unwrap();
            }
        });
    }

    fn per_connection_server(path: PathBuf, replies: Vec<Vec<u8>>, seen: mpsc::Sender<Vec<u8>>) {
        let listener = UnixListener::bind(&path).unwrap();
        std::thread::spawn(move || {
            for reply in replies {
                let (mut stream, _) = listener.accept().unwrap();
                seen.send(read_request(&mut stream)).unwrap();
                stream.write_all(&reply).unwrap();
            }
        });
    }

    fn reply(data: &[u8]) -> Vec<u8> {
        let mut reply = vec![0, (data.len() >> 8) as u8, data.len() as u8];
        reply.extend_from_slice(data);
        reply
    }

    #[test]
    fn certificate_protocol_and_signature_round_trip() {
        let dir = std::env::temp_dir().join(format!("oem-mfi-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("mfi.sock");
        let (seen, requests) = mpsc::channel();
        shared_server(
            path.clone(),
            vec![reply(&[3]), reply(&[1, 2, 3]), reply(&[0xaa, 0x55])],
            seen,
        );
        let mut chip = OemCoprocessor::new(&path);
        assert_eq!(chip.protocol_major().unwrap(), 3);
        assert_eq!(chip.read_certificate().unwrap(), vec![1, 2, 3]);
        assert_eq!(
            chip.generate_challenge_response(&[0x55]).unwrap(),
            vec![0xaa, 0x55]
        );
        assert_eq!(requests.recv().unwrap(), vec![OP_PROTOCOL_MAJOR]);
        assert_eq!(requests.recv().unwrap(), vec![OP_GET_CERT]);
        assert_eq!(requests.recv().unwrap(), vec![OP_SIGN, 0, 1, 0x55]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_refused_or_oversized_reply_is_an_error() {
        let dir = std::env::temp_dir().join(format!("oem-mfi-bad-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("mfi.sock");
        let (seen, _requests) = mpsc::channel();
        per_connection_server(path.clone(), vec![vec![1, 0, 0], vec![0, 0xff, 0xff]], seen);
        let mut chip = OemCoprocessor::new(&path);
        assert!(chip.read_certificate().is_err());
        assert!(chip.read_certificate().is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
