use std::{
    collections::BTreeMap,
    ops::{Deref, DerefMut},
};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default, JsonSchema)]
#[schemars(transparent)]
pub struct Metadata(pub BTreeMap<String, String>);

impl Deref for Metadata {
    type Target = BTreeMap<String, String>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for Metadata {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::Metadata;

    /// Metadata used to be a `HashMap`. It is a `BTreeMap` so that every replica serializes it
    /// identically, and both encode as a plain map, so data written before still reads back.
    #[test]
    fn reads_data_written_as_a_hashmap() {
        let legacy: HashMap<String, String> = [("b", "2"), ("a", "1"), ("c", "3")]
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .into();
        let expected = Metadata(legacy.clone().into_iter().collect());

        let postcard_bytes = postcard::to_allocvec(&legacy).unwrap();
        assert_eq!(
            postcard::from_bytes::<Metadata>(&postcard_bytes).unwrap(),
            expected
        );

        let msgpack_bytes = rmp_serde::to_vec(&legacy).unwrap();
        assert_eq!(
            rmp_serde::from_slice::<Metadata>(&msgpack_bytes).unwrap(),
            expected
        );
    }

    #[test]
    fn serializes_in_key_order() {
        let a = Metadata(
            [("x", "1"), ("a", "2")]
                .map(|(k, v)| (k.to_owned(), v.to_owned()))
                .into(),
        );
        let bytes = postcard::to_allocvec(&a).unwrap();
        assert_eq!(bytes, b"\x02\x01a\x012\x01x\x011");
    }
}
