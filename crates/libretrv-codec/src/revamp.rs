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
}
