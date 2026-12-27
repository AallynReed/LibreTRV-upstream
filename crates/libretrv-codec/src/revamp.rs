//! LibreTRV's own messages about class revamps (`libretrv_content::revamp`), which the game's exe
//! knows nothing of. A client says at its login which revamps it knows, and only such a client is
//! ever sent the others. The type ids start at `0x5256_0000`, above every one the exe registers
//! (all below `0x1000_0000`).

use bytes::Bytes;

use crate::generated::exe_103_457::AuthSessionData;
use crate::limits::ParseLimits;
use crate::raw::{FieldsError, RawField, RawMessage, RawValue};
use crate::typed::{EnvelopePayload, Message};

/// The inner type of [`known`]'s `AUTH_SESSION_DATA`, `{0: a list of names}`.
pub const KNOWN: u32 = 0x5256_0001;

/// The most names one message is read for, and the longest a name may be, in bytes.
const MOST_NAMES: usize = 64;
const LONGEST_NAME: usize = 64;

/// The `AUTH_SESSION_DATA` a client sends once, after its `SD_LOGIN_FOLLOWUP` and before it joins a
/// world: the names of the revamps it knows (`libretrv_content::revamp::Revamp::name`). A server
/// that does not know the message leaves it unanswered.
#[must_use]
pub fn known<'a>(names: impl IntoIterator<Item = &'a str>) -> RawMessage {
    let names = names.into_iter();
    let names = names.map(|name| RawValue::Bytes(Bytes::copy_from_slice(name.as_bytes())));
    AuthSessionData {
        body: EnvelopePayload::from_fields(&[RawField::list(0, names.collect())]),
        inner_type: Some(KNOWN),
        ..AuthSessionData::default()
    }
    .to_raw()
}

/// The names in the body of a [`KNOWN`] message; those too long or past the most are left out.
pub fn read_known(body: &EnvelopePayload, limits: ParseLimits) -> Result<Vec<String>, FieldsError> {
    let fields = body.parse_with(limits)?;
    let names = fields.iter().find(|field| field.num == 0);
    let names = names.and_then(|field| field.value.as_list());
    let names = names.unwrap_or_default().iter().filter_map(|name| {
        let name = std::str::from_utf8(name.as_bytes()?).ok()?;
        (name.len() <= LONGEST_NAME).then(|| name.to_owned())
    });
    Ok(names.take(MOST_NAMES).collect())
}

/// Reads what a message of ours holds, each by its field number; `None` when one is missing or of
/// another form.
struct Held<'a>(&'a RawMessage);

impl Held<'_> {
    fn value(&self, num: u32) -> Option<&RawValue> {
        Some(&self.0.field(num)?.value)
    }

    fn uint<T: TryFrom<i128>>(&self, num: u32) -> Option<T> {
        T::try_from(self.value(num)?.as_int()?).ok()
    }

    fn seconds(&self, num: u32) -> Option<f64> {
        self.value(num)?.as_f64()
    }
}

/// How many stacks of the ramp a ninja has on an enemy now, sent to its own player alone on the
/// world connection: `{0: the ninja's entity, 1: the enemy's, 2: the stacks, 0 for none any more,
/// 3: when they go unless another comes, on the world's clock in seconds, left out with none}`.
#[derive(Clone, Debug, PartialEq)]
pub struct Ramp {
    pub ninja: u64,
    pub enemy: u64,
    pub stacks: u32,
    pub until: Option<f64>,
}

impl Ramp {
    pub const TYPE_ID: u32 = 0x5256_0004;

    #[must_use]
    pub fn to_raw(&self) -> RawMessage {
        let mut fields = vec![
            RawField::uint(0, self.ninja),
            RawField::uint(1, self.enemy),
            RawField::uint(2, u64::from(self.stacks)),
        ];
        fields.extend(self.until.map(|until| RawField::f64(3, until)));
        RawMessage {
            type_id: Self::TYPE_ID,
            fields,
        }
    }

    /// Reads one; `None` for another message or one that lacks a field.
    #[must_use]
    pub fn from_raw(message: &RawMessage) -> Option<Self> {
        let held = Held((message.type_id == Self::TYPE_ID).then_some(message)?);
        Some(Self {
            ninja: held.uint(0)?,
            enemy: held.uint(1)?,
            stacks: held.uint(2)?,
            until: held.seconds(3),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The message as the client contract has it, byte for byte.
    #[test]
    fn known_goes_as_the_contract_says() {
        let message = known(["revamp:neonninja:1"]);
        let mut wire = vec![0x0E, 0x17, 0x1F, 0x01, 0x06, 0x12];
        let bytes = message.encode().unwrap();
        wire.extend_from_slice(b"revamp:neonninja:1");
        wire.extend_from_slice(&[0x0F, 0x13, 0x81, 0x80, 0xD8, 0x92, 0x05, 0x0F]);
        assert_eq!(bytes[4..8], AuthSessionData::TYPE_ID.to_le_bytes());
        assert_eq!(bytes[8..], wire, "{:02x?}", &bytes[8..]);
        let read = RawMessage::parse(bytes.clone());
        let read = AuthSessionData::from_raw(&read.unwrap()).unwrap();
        assert_eq!(read.inner_type, Some(KNOWN));
        let names = read_known(&read.body, ParseLimits::default()).unwrap();
        assert_eq!(names, ["revamp:neonninja:1"]);
    }

    #[test]
    fn names_past_the_bounds_are_left_out() {
        let read = |fields: &[RawField]| {
            read_known(
                &EnvelopePayload::from_fields(fields),
                ParseLimits::default(),
            )
            .unwrap()
        };
        let name = |name: &str| RawValue::Bytes(Bytes::copy_from_slice(name.as_bytes()));
        assert!(read(&[]).is_empty() && read(&[RawField::text(0, "revamp")]).is_empty());
        let long = "x".repeat(LONGEST_NAME + 1);
        let odd = [
            name(&long),
            RawValue::One,
            name("a"),
            RawValue::Bytes(Bytes::from_static(&[0xFF])),
        ];
        assert_eq!(read(&[RawField::list(0, odd.to_vec())]), ["a"]);
        let many = vec![name("a"); MOST_NAMES + 9];
        assert_eq!(read(&[RawField::list(0, many)]).len(), MOST_NAMES);
    }

    #[test]
    fn world_messages_read_as_written() {
        let again = |message: RawMessage| RawMessage::parse(message.encode().unwrap()).unwrap();
        for until in [Some(4.5), None] {
            let ramp = Ramp {
                ninja: 41,
                enemy: 7,
                stacks: until.map_or(0, |_| 5),
                until,
            };
            assert_eq!(Ramp::from_raw(&again(ramp.to_raw())), Some(ramp));
        }
    }
}
