//! Reading a DNS message apart into the fields a case asserts on.
//!
//! Written by hand, and that is the point rather than an oversight.
//! The subject under comparison *is* a `hickory-server`, so a reader
//! built out of `hickory-proto` could agree with it about the wrong
//! thing and pass: two halves of one library will always decode what
//! the other encoded. These hundred-odd lines know what RFC 1035
//! section 4 says a message looks like and nothing about what produced
//! one, which is what makes an expectation here an expectation about
//! the bytes on the wire.
//!
//! It is also why nothing here panics or unwraps. Every length in a
//! message was chosen by whoever sent the datagram, so a truncated
//! name, a compression pointer that loops and a record whose data
//! runs off the end are all inputs rather than impossibilities: each
//! is an error naming where it was found, and the case that carries
//! such bytes fails saying so.
//!
//! What is deliberately *not* read: EDNS options are left as the
//! additional section's opaque record data. A case that wants to
//! assert on the EDNS Extended DNS Error the reference emits asserts
//! on `additional-records`, where the whole OPT shows up as its own
//! bytes -- which is honest, since the one such measurement in the
//! corpus is a divergence and the comparison only has to see that the
//! two differ.

use std::fmt::Write as _;

use crate::compare::hex;

/// The `qr` bit: this message is a response.
pub const QR: u16 = 0x8000;
/// The `aa` bit: the responder is authoritative for the question.
pub const AA: u16 = 0x0400;
/// The `tc` bit: the message was truncated.
pub const TC: u16 = 0x0200;
/// The `rd` bit, echoed from the query: recursion was desired.
pub const RD: u16 = 0x0100;
/// The `ra` bit: recursion is available.
pub const RA: u16 = 0x0080;

/// The twelve-octet header, a question and three record sections.
pub struct Message {
    /// The identifier the query chose and the reply echoes.
    pub id: u16,
    /// The flags word whole, so a case can assert the exact value the
    /// reference implementation was measured emitting.
    pub flags: u16,
    /// The four counts, as the header states them -- which is not
    /// necessarily how many records follow, and the `counts-match-
    /// sections` agreement is what says so.
    pub counts: [u16; 4],
    /// The question section, rendered.
    pub question: String,
    /// The answer, authority and additional sections.
    pub answers: Vec<Record>,
    pub authorities: Vec<Record>,
    pub additionals: Vec<Record>,
    /// How many octets of DNS message there were.
    pub octets: usize,
}

/// One resource record.
pub struct Record {
    /// The owner name, as dotted labels with a trailing dot.
    ///
    /// Compression is followed on the way in, so an owner name written
    /// out and the same name written as a pointer read the same here.
    /// That is deliberate: which of the two an implementation chooses
    /// is optional in RFC 1035 section 4.1.4 and a receiver must
    /// accept either, so a case comparing records compares *names*,
    /// and the encoding shows up in `message-length` instead.
    pub name: String,
    /// The type, as the number on the wire.
    pub rtype: u16,
    /// The class, likewise.
    pub class: u16,
    /// How long it may be cached, which a case asserts on separately
    /// from the record: two implementations legitimately publish one
    /// record at two lifetimes, and a comparison that could not say
    /// "the same record, a different TTL" would have to call that a
    /// different record.
    pub ttl: u32,
    /// The record's data, rendered for the types this project serves
    /// and as hex for everything else.
    pub data: String,
}

impl Record {
    /// The record without its TTL, which is what `answer-records`
    /// compares.
    ///
    /// An EDNS OPT is rendered its own way, because RFC 6891 reuses
    /// two of its fields for something else: what is a class in every
    /// other record is the sender's UDP payload size, and reading one
    /// as "class 1232" would be a rendering that misleads. The TTL
    /// slot is likewise the extended response code and flags, and it
    /// is still compared -- `additional-ttls` on an OPT asserts on
    /// those rather than on a lifetime, which is the honest reading of
    /// the field and is what a case naming it is told here.
    fn rendering(&self) -> String {
        if self.rtype == 41 {
            return format!("{} OPT udp {} [{}]", self.name, self.class, self.data);
        }

        format!(
            "{} {} {} {}",
            self.name,
            class_name(self.class),
            type_name(self.rtype),
            self.data
        )
    }
}

impl Message {
    /// Every record in the named section.
    pub fn section(&self, which: Section) -> &[Record] {
        match which {
            Section::Answer => &self.answers,
            Section::Authority => &self.authorities,
            Section::Additional => &self.additionals,
        }
    }

    /// One section's records, each without its TTL.
    pub fn records(&self, which: Section) -> Vec<String> {
        self.section(which).iter().map(Record::rendering).collect()
    }

    /// One section's TTLs, in the order the records are in.
    pub fn ttls(&self, which: Section) -> Vec<u32> {
        self.section(which)
            .iter()
            .map(|record| record.ttl)
            .collect()
    }

    /// The four-bit opcode.
    pub fn opcode(&self) -> u16 {
        (self.flags >> 11) & 0x000f
    }

    /// The four-bit response code.
    pub fn rcode(&self) -> u16 {
        self.flags & 0x000f
    }

    /// A line a reader can take in: the status, the flags that are
    /// set, the counts and every record.
    pub fn rendering(&self) -> String {
        let mut rendered = format!(
            "{} octets, id {}, flags {:#06x} [{}], status {}, counts {:?}, question {}",
            self.octets,
            self.id,
            self.flags,
            self.set_flags().join(" "),
            rcode_name(self.rcode()),
            self.counts,
            self.question,
        );
        for (name, which) in [
            ("answer", Section::Answer),
            ("authority", Section::Authority),
            ("additional", Section::Additional),
        ] {
            for record in self.section(which) {
                // A write to a String cannot fail; the result is
                // discarded rather than unwrapped because this rig
                // obeys `unwrap_used` like ordinary code.
                let _ = write!(
                    rendered,
                    "; {name} {} ttl {}",
                    record.rendering(),
                    record.ttl
                );
            }
        }

        rendered
    }

    /// The flag bits that are set, by name.
    fn set_flags(&self) -> Vec<&'static str> {
        [(QR, "qr"), (AA, "aa"), (TC, "tc"), (RD, "rd"), (RA, "ra")]
            .into_iter()
            .filter(|(bit, _)| self.flags & bit == *bit)
            .map(|(_, name)| name)
            .collect()
    }
}

/// Which record section a field names.
#[derive(Clone, Copy)]
pub enum Section {
    Answer,
    Authority,
    Additional,
}

impl Section {
    /// The count in the header that is supposed to describe it.
    pub fn count(self, message: &Message) -> u16 {
        match self {
            Section::Answer => message.counts[1],
            Section::Authority => message.counts[2],
            Section::Additional => message.counts[3],
        }
    }
}

/// Read a DNS message out of the octets a datagram carried.
pub fn read(bytes: &[u8]) -> Result<Message, String> {
    let header = bytes
        .get(..12)
        .ok_or_else(|| format!("is {} octets, where a DNS header is twelve", bytes.len()))?;
    let id = u16::from_be_bytes([header[0], header[1]]);
    let flags = u16::from_be_bytes([header[2], header[3]]);
    let counts = [
        u16::from_be_bytes([header[4], header[5]]),
        u16::from_be_bytes([header[6], header[7]]),
        u16::from_be_bytes([header[8], header[9]]),
        u16::from_be_bytes([header[10], header[11]]),
    ];

    let mut at = 12;
    let mut questions = Vec::new();
    for _ in 0..counts[0] {
        let (name, next) = name(bytes, at)?;
        let rtype = short(bytes, next)?;
        let class = short(bytes, next + 2)?;
        at = next + 4;
        questions.push(format!("{name} {} {}", class_name(class), type_name(rtype)));
    }

    let mut sections: Vec<Vec<Record>> = Vec::with_capacity(3);
    for count in &counts[1..] {
        let mut records = Vec::new();
        for _ in 0..*count {
            let (record, next) = record(bytes, at)?;
            records.push(record);
            at = next;
        }
        sections.push(records);
    }
    // Three sections were read, so three were pushed; `into_iter`
    // rather than indexing so that a short vector is an error here
    // instead of a panic.
    let mut sections = sections.into_iter();
    let (Some(answers), Some(authorities), Some(additionals)) =
        (sections.next(), sections.next(), sections.next())
    else {
        return Err("has fewer than three record sections, which cannot happen".to_owned());
    };

    Ok(Message {
        id,
        flags,
        counts,
        question: questions.join(", "),
        answers,
        authorities,
        additionals,
        octets: bytes.len(),
    })
}

/// One record, and where the next one starts.
fn record(bytes: &[u8], at: usize) -> Result<(Record, usize), String> {
    let (name, next) = name(bytes, at)?;
    let rtype = short(bytes, next)?;
    let class = short(bytes, next + 2)?;
    let ttl = u32::from(short(bytes, next + 4)?) << 16 | u32::from(short(bytes, next + 6)?);
    let length = usize::from(short(bytes, next + 8)?);
    let start = next + 10;
    let data = bytes.get(start..start + length).ok_or_else(|| {
        format!(
            "holds a record at octet {at} whose data runs {length} octets from {start}, past the \
             end of a {} octet message",
            bytes.len()
        )
    })?;

    Ok((
        Record {
            name,
            rtype,
            class,
            ttl,
            data: rdata(bytes, rtype, data, start)?,
        },
        start + length,
    ))
}

/// A record's data, rendered.
fn rdata(bytes: &[u8], rtype: u16, data: &[u8], at: usize) -> Result<String, String> {
    match rtype {
        // A: four octets of address.
        1 => match data {
            [a, b, c, d] => Ok(format!("{a}.{b}.{c}.{d}")),
            _ => Err(format!(
                "holds an A record at octet {at} with {} octets of data rather than four",
                data.len()
            )),
        },
        // PTR, NS, CNAME: one name, which may be compressed, so it is
        // read against the whole message rather than against the slice.
        2 | 5 | 12 => {
            let (name, _) = name(bytes, at)?;
            Ok(name)
        }
        // SOA: two names and five thirty-two bit numbers.
        6 => {
            let (mname, next) = name(bytes, at)?;
            let (rname, next) = name(bytes, next)?;
            let mut numbers = Vec::with_capacity(5);
            for index in 0..5 {
                let offset = next + index * 4;
                numbers.push(
                    u32::from(short(bytes, offset)?) << 16 | u32::from(short(bytes, offset + 2)?),
                );
            }
            Ok(format!(
                "{mname} {rname} {}",
                numbers
                    .iter()
                    .map(u32::to_string)
                    .collect::<Vec<String>>()
                    .join(" ")
            ))
        }
        // TXT: one or more character-strings, each a length octet and
        // that many octets of text (RFC 1035 section 3.3.14). Rendered
        // as the quoted strings rather than as hex, because the thing
        // a case about a text record asserts is *which strings and how
        // many* -- one record holding two strings and one holding the
        // two joined by a space are different answers with the same
        // text in them, and a hex rendering compares them correctly
        // and says nothing to whoever reads the failure.
        16 => {
            let mut strings = Vec::new();
            let mut offset = 0;
            while offset < data.len() {
                let length = usize::from(data[offset]);
                offset += 1;
                let string = data.get(offset..offset + length).ok_or_else(|| {
                    format!(
                        "holds a TXT record at octet {at} whose character-string claims {length} \
                         octets and has {} left",
                        data.len() - offset
                    )
                })?;
                offset += length;
                strings.push(format!("\"{}\"", String::from_utf8_lossy(string)));
            }

            Ok(strings.join(" "))
        }
        // Everything else as its own bytes, which is what an EDNS OPT
        // record and anything this project does not serve comes out as.
        _ => Ok(hex(data)),
    }
}

/// A sixteen-bit number at `at`.
fn short(bytes: &[u8], at: usize) -> Result<u16, String> {
    let pair = bytes.get(at..at + 2).ok_or_else(|| {
        format!(
            "ends before the two octets at {at} that a {} octet message was read for",
            bytes.len()
        )
    })?;

    Ok(u16::from_be_bytes([pair[0], pair[1]]))
}

/// A name at `at`, and the offset after it.
///
/// Compression pointers are followed, with a bound on how many: a
/// message whose pointers form a cycle is a datagram somebody sent and
/// has to be an error rather than a loop. The offset returned is the
/// one after the name *as written at `at`*, which for a pointer is two
/// octets on, because that is where the next field is.
fn name(bytes: &[u8], at: usize) -> Result<(String, usize), String> {
    let mut labels: Vec<String> = Vec::new();
    let mut cursor = at;
    let mut after: Option<usize> = None;
    let mut hops = 0;

    loop {
        let length = *bytes.get(cursor).ok_or_else(|| {
            format!(
                "holds a name starting at octet {at} that runs past the end of a {} octet message",
                bytes.len()
            )
        })?;

        // The top two bits set is a pointer to somewhere earlier in
        // the message; anything else with them set is reserved and is
        // not something to guess at.
        if length & 0xc0 == 0xc0 {
            let target = usize::from(u16::from_be_bytes([
                length & 0x3f,
                *bytes.get(cursor + 1).ok_or_else(|| {
                    format!("holds a truncated compression pointer at octet {cursor}")
                })?,
            ]));
            hops += 1;
            if hops > 16 {
                return Err(format!(
                    "holds a name at octet {at} whose compression pointers go round in a circle"
                ));
            }
            if target >= bytes.len() {
                return Err(format!(
                    "holds a compression pointer at octet {cursor} to octet {target}, past the \
                     end of a {} octet message",
                    bytes.len()
                ));
            }
            after = after.or(Some(cursor + 2));
            cursor = target;
            continue;
        }
        if length & 0xc0 != 0 {
            return Err(format!(
                "holds a label at octet {cursor} whose length octet {length:#04x} has a reserved \
                 bit set"
            ));
        }

        cursor += 1;
        if length == 0 {
            break;
        }
        let label = bytes
            .get(cursor..cursor + usize::from(length))
            .ok_or_else(|| {
                format!(
                    "holds a label at octet {cursor} of {length} octets, past the end of a {} \
                     octet message",
                    bytes.len()
                )
            })?;
        // Rendered the way a name is written, with anything that is
        // not printable ASCII escaped: a label is eight-bit and a
        // query's name was chosen by whoever sent it.
        labels.push(
            label
                .iter()
                .map(|octet| {
                    if octet.is_ascii_graphic() && *octet != b'.' && *octet != b'\\' {
                        char::from(*octet).to_string()
                    } else {
                        format!("\\{octet:03}")
                    }
                })
                .collect::<String>(),
        );
        cursor += usize::from(length);
    }

    let rendered = if labels.is_empty() {
        ".".to_owned()
    } else {
        format!("{}.", labels.join("."))
    };

    Ok((rendered, after.unwrap_or(cursor)))
}

/// A class as it is written, for the two that occur here.
fn class_name(class: u16) -> String {
    match class {
        1 => "IN".to_owned(),
        255 => "ANY".to_owned(),
        other => format!("CLASS{other}"),
    }
}

/// A type as it is written, for the types this project meets.
fn type_name(rtype: u16) -> String {
    match rtype {
        1 => "A".to_owned(),
        2 => "NS".to_owned(),
        5 => "CNAME".to_owned(),
        6 => "SOA".to_owned(),
        12 => "PTR".to_owned(),
        16 => "TXT".to_owned(),
        28 => "AAAA".to_owned(),
        41 => "OPT".to_owned(),
        252 => "AXFR".to_owned(),
        255 => "ANY".to_owned(),
        other => format!("TYPE{other}"),
    }
}

/// A response code as it is written.
fn rcode_name(rcode: u16) -> String {
    match rcode {
        0 => "NOERROR".to_owned(),
        1 => "FORMERR".to_owned(),
        2 => "SERVFAIL".to_owned(),
        3 => "NXDOMAIN".to_owned(),
        4 => "NOTIMP".to_owned(),
        5 => "REFUSED".to_owned(),
        other => format!("RCODE{other}"),
    }
}
