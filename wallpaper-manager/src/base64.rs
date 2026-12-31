//! Base64, which is how GitHub wants to get files.

const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn encode(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for part in bytes.chunks(3) {
        let number = part.iter().fold(0, |number, byte| number << 8 | u32::from(*byte)) << (8 * (3 - part.len()));
        for index in 0..4 {
            let letter = LETTERS[(number >> (18 - 6 * index)) as usize & 63];
            text.push(if index <= part.len() { letter as char } else { '=' });
        }
    }
    text
}

#[cfg(test)]
pub fn decode(text: &str) -> Vec<u8> {
    let value = |letter: u8| LETTERS.iter().position(|other| *other == letter).map(|value| value as u32);
    let (mut bytes, mut number, mut bits) = (Vec::new(), 0, 0);
    for value in text.bytes().map_while(value) {
        (number, bits) = (number << 6 | value, bits + 6);
        if bits >= 8 {
            bits -= 8;
            bytes.push((number >> bits) as u8);
        }
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_are_those_of_everyone_else() {
        // From RFC 4648.
        for (plain, encoded) in
            [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foob", "Zm9vYg=="), ("fooba", "Zm9vYmE=")]
        {
            assert_eq!((encode(plain.as_bytes()).as_str(), decode(encoded)), (encoded, plain.into()));
        }
        assert_eq!(encode(&[0xFB, 0xFF, 0xBF]), "+/+/");
    }

    #[test]
    fn every_byte_survives() {
        let bytes: Vec<u8> = (0..=255).cycle().take(1000).collect();
        for length in 990..1000 {
            assert_eq!(decode(&encode(&bytes[..length])), bytes[..length]);
        }
    }
}
