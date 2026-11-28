//! Generated JSON documents for byte-for-byte checks (RUN-3), shared by the engine's tests and the
//! behaviors crate's test of the engine through the door on every protocol.

/// A small deterministic generator, so a failure replays.
pub struct Gen(u64);

impl Gen {
    pub const fn new() -> Self {
        Self(0x9E37_79B9_7F4A_7C15)
    }

    /// A whole document, with whitespace around it.
    pub fn document(&mut self) -> String {
        format!("{}{}{}", self.space(), self.value(3), self.space())
    }

    fn next(&mut self, n: usize) -> usize {
        // xorshift64
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 % n as u64).unwrap()
    }

    fn pick<'a>(&mut self, of: &[&'a str]) -> &'a str {
        of[self.next(of.len())]
    }

    fn space(&mut self) -> &'static str {
        self.pick(&["", "", " ", "\n", "\t", "\r\n  "])
    }

    /// A JSON value event data's rules take, as text no parser would write back the same:
    /// whitespace anywhere, keys in no order, integers above 2^53, escapes and raw UTF-8.
    fn value(&mut self, depth: u32) -> String {
        let kind = if depth == 0 {
            self.next(3)
        } else {
            self.next(5)
        };
        match kind {
            0 => self
                .pick(&[
                    "9007199254740993",
                    "-0",
                    "1.50",
                    "1e2",
                    "123456789012345678901234567890",
                    "true",
                    "null",
                ])
                .to_owned(),
            1 | 2 => {
                let parts = [
                    "a",
                    "é",
                    "😀",
                    "\\n",
                    "\\\"",
                    "\\u00e9",
                    "\\ud83d\\ude00",
                    " ",
                    "\\/",
                ];
                let s: String = (0..self.next(4)).map(|_| self.pick(&parts)).collect();
                format!("\"{s}\"")
            }
            3 => {
                let items: Vec<_> = (0..self.next(4))
                    .map(|_| format!("{}{}{}", self.space(), self.value(depth - 1), self.space()))
                    .collect();
                format!("[{}]", items.join(","))
            }
            _ => {
                let mut keys: Vec<usize> = (0..self.next(4)).collect();
                // Distinct keys in a shuffled order, some escaped.
                for i in (1..keys.len()).rev() {
                    keys.swap(i, self.next(i + 1));
                }
                let members: Vec<_> = keys
                    .into_iter()
                    .map(|k| {
                        let key = if self.next(2) == 0 {
                            format!("k{k}")
                        } else {
                            format!("\\u006b{k}")
                        };
                        let (a, b, c) = (self.space(), self.space(), self.space());
                        format!("{a}\"{key}\"{b}:{c}{}", self.value(depth - 1))
                    })
                    .collect();
                format!("{{{}}}", members.join(","))
            }
        }
    }
}
