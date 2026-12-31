//! Convert wordfreq's large_zh cBpack v1 into a reproducible word-frequency table.
use super::{is_han, paths};
use anyhow::{Context, Result, bail, ensure};
use flate2::{Compression, read::MultiGzDecoder, write::GzEncoder};
use std::{
    collections::HashSet,
    fs::File,
    io::{Read, Write},
    path::Path,
};

const LIMIT: usize = 16 << 20;
// Exact MessagePack map emitted by wordfreq 3.1.1: {"format":"cB","version":1}.
const HEADER: &[u8] = b"\x82\xa6format\xa2cB\xa7version\x01";

// Only the array and UTF-8 string encodings are needed after the header.
fn read<const N: usize>(data: &mut &[u8]) -> Result<[u8; N]> {
    let mut bytes = [0; N];
    data.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn array(data: &mut &[u8]) -> Result<usize> {
    let [tag] = read::<1>(data)?;
    Ok(match tag {
        0x90..=0x9f => usize::from(tag & 15),
        0xdc => usize::from(u16::from_be_bytes(read(data)?)),
        0xdd => u32::from_be_bytes(read(data)?) as usize,
        _ => bail!("invalid wordfreq array marker"),
    })
}

fn word<'a>(data: &mut &'a [u8]) -> Result<&'a str> {
    let [tag] = read::<1>(data)?;
    let len = match tag {
        0xa0..=0xbf => usize::from(tag & 31),
        0xd9 => usize::from(u8::from_be_bytes(read(data)?)),
        0xda => usize::from(u16::from_be_bytes(read(data)?)),
        0xdb => u32::from_be_bytes(read(data)?) as usize,
        _ => bail!("invalid wordfreq string marker"),
    };
    let (bytes, rest) = data
        .split_at_checked(len)
        .context("truncated wordfreq string")?;
    *data = rest;
    Ok(std::str::from_utf8(bytes)?)
}

fn extract(mut data: &[u8]) -> Result<Vec<u8>> {
    let count = array(&mut data)?;
    ensure!((2..=902).contains(&count), "invalid wordfreq bucket count");
    data = data
        .strip_prefix(HEADER)
        .context("invalid wordfreq header")?;
    let mut out = GzEncoder::new(Vec::new(), Compression::best());
    let mut seen = HashSet::new();
    // Bucket zero follows the header. Empty buckets count, and the first
    // occurrence of a word always has the highest frequency.
    for bin in 0..count - 1 {
        let zipf = 900 - bin;
        for _ in 0..array(&mut data)? {
            let text = word(&mut data)?;
            if zipf >= 200
                && (1..=6).contains(&text.chars().count())
                && text.chars().all(is_han)
                && seen.insert(text)
            {
                writeln!(out, "{text}\t{zipf}")?;
            }
        }
    }
    ensure!(data.is_empty(), "trailing data in wordfreq file");
    Ok(out.finish()?)
}

pub(super) fn convert(input: &Path, output: &Path) -> Result<()> {
    let mut data = Vec::new();
    MultiGzDecoder::new(File::open(input)?)
        .take(LIMIT as u64 + 1)
        .read_to_end(&mut data)?;
    ensure!(
        data.len() <= LIMIT,
        "decompressed wordfreq data exceeds 16 MiB"
    );
    paths::atomic_write(output, &extract(&data)?, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_empty_bins_and_keeps_the_first_match_through_zipf_two() -> Result<()> {
        // One header and 702 buckets. Only bins 699, 700 and 701 contain words.
        let mut data = b"\xdc\x02\xbf".to_vec();
        data.extend_from_slice(HEADER);
        data.extend([0x90; 699]);
        data.push(0x94);
        for text in ["早", "安", "混A", "一二三四五六七"] {
            data.push(0xa0 + text.len() as u8);
            data.extend_from_slice(text.as_bytes());
        }
        data.extend_from_slice(&[0xdc, 0, 2, 0xa3]);
        data.extend_from_slice("早".as_bytes());
        data.extend_from_slice(&[0xd9, 18]);
        data.extend_from_slice("一二三四五六".as_bytes());
        data.extend_from_slice(&[0x91, 0xa3]);
        data.extend_from_slice("晚".as_bytes());
        let compressed = extract(&data)?;
        assert_eq!(compressed, extract(&data)?);
        let mut tsv = String::new();
        MultiGzDecoder::new(&compressed[..]).read_to_string(&mut tsv)?;
        assert_eq!(tsv, "早\t201\n安\t201\n一二三四五六\t200\n");
        data.pop();
        assert!(extract(&data).is_err());
        Ok(())
    }

    #[test]
    fn rejects_bad_headers_lengths_utf8_and_trailing_data() {
        assert!(extract(&[]).is_err());
        assert!(extract(b"\x92\x80\x90").is_err());
        for tail in [
            &b"\x91\xdb\xff\xff\xff\xff"[..],
            b"\x91\xa1\xff",
            b"\x90\x90",
            b"\xdd\x00",
        ] {
            assert!(extract(&[&b"\x92"[..], HEADER, tail].concat()).is_err());
        }
    }
}
