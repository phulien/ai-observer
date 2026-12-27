//! Reads the messages that pass through a WebSocket, which Codex uses.

/// Puts the messages of one direction together again.
#[derive(Default)]
pub struct Messages {
    unread: Vec<u8>,
    /// The parts of a message that is not finished yet.
    message: Vec<u8>,
}

impl Messages {
    /// Returns the messages that end in these bytes.
    pub fn read(&mut self, bytes: &[u8]) -> Vec<Vec<u8>> {
        self.unread.extend_from_slice(bytes);
        let mut messages = Vec::new();
        let mut read = 0;
        while let Some(frame) = Frame::parse(&self.unread[read..]) {
            let start = read + frame.start;
            read += frame.end;
            // The others only keep the connection open, or close it.
            if frame.kind > 2 {
                continue;
            }
            let data = &self.unread[start..read];
            let mask = frame.mask.iter().cycle();
            self.message
                .extend(data.iter().zip(mask).map(|(b, m)| b ^ m));
            if frame.last {
                messages.push(std::mem::take(&mut self.message));
            }
        }
        self.unread.drain(..read);
        messages
    }
}

struct Frame {
    /// 0 continues a message, 1 is text and 2 is bytes.
    kind: u8,
    /// Whether it ends the message.
    last: bool,
    /// Every byte from an agent is changed with this. Zeros change nothing.
    mask: [u8; 4],
    /// Where its data starts and ends.
    start: usize,
    end: usize,
}

impl Frame {
    /// Empty if some of the frame has not arrived yet.
    fn parse(bytes: &[u8]) -> Option<Frame> {
        let (first, second) = (*bytes.first()?, *bytes.get(1)?);
        let (length, mut start) = match second & 0x7f {
            126 => {
                let length = bytes.get(2..4)?.try_into().ok()?;
                (u16::from_be_bytes(length).into(), 4)
            }
            127 => {
                let length = bytes.get(2..10)?.try_into().ok()?;
                (u64::from_be_bytes(length), 10)
            }
            length => (length.into(), 2),
        };
        let mut mask = [0; 4];
        if second & 0x80 != 0 {
            mask = bytes.get(start..start + 4)?.try_into().ok()?;
            start += 4;
        }
        let end = start.checked_add(length.try_into().ok()?)?;
        (bytes.len() >= end).then_some(Frame {
            kind: first & 0x0f,
            last: first & 0x80 != 0,
            mask,
            start,
            end,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_can_be_split_anywhere() {
        let long = "long ".repeat(20_000);
        let mut bytes = vec![0x81, 0x85, 1, 2, 3, 4]; // "Hello", masked
        bytes.extend([b'H' ^ 1, b'e' ^ 2, b'l' ^ 3, b'l' ^ 4, b'o' ^ 1]);
        bytes.extend([0x01, 2, b'a', b'b']); // the start of a message
        bytes.extend([0x89, 1, b'!']); // a ping in the middle of it
        bytes.extend([0x80, 1, b'c']); // its end
        bytes.extend([0x81, 126, 1, 0]); // 256 bytes
        bytes.extend(&long.as_bytes()[..256]);
        bytes.extend([0x81, 127, 0, 0, 0, 0, 0, 1, 0x86, 0xa0]); // 100,000
        bytes.extend(long.as_bytes());
        for size in [1, 7, bytes.len()] {
            let mut messages = Messages::default();
            let read: Vec<_> = bytes
                .chunks(size)
                .flat_map(|chunk| messages.read(chunk))
                .map(|m| String::from_utf8(m).unwrap())
                .collect();
            assert_eq!(read, ["Hello", "abc", &long[..256], &long]);
        }
    }
}
