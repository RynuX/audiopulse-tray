//! Format HDR d'une vidéo : ce qu'en disent le conteneur (courbe de transfert,
//! configuration Dolby Vision) et la première image (HDR10+ n'est annoncé que
//! là). Module pur, appelé par `media.rs`.

use std::io::{Read, Seek, SeekFrom};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transfer {
    /// SMPTE ST 2084, la courbe du HDR10.
    Pq,
    Hlg,
}

impl Transfer {
    /// Code H.273, le même dans Matroska, MP4 et les flux.
    pub fn from_code(c: u64) -> Option<Transfer> {
        match c {
            16 => Some(Transfer::Pq),
            18 => Some(Transfer::Hlg),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VideoHdr {
    pub transfer: Option<Transfer>,
    pub hdr10plus: bool,
    pub dolby_vision: bool,
}

impl VideoHdr {
    /// Badges à afficher ; vide pour une vidéo SDR. Un film peut porter à la
    /// fois HDR10+ et Dolby Vision ; HDR10 n'est que leur base commune.
    pub fn labels(&self) -> Vec<&'static str> {
        let mut v = Vec::new();
        if self.hdr10plus {
            v.push("HDR10+");
        }
        if self.dolby_vision {
            v.push("Dolby Vision");
        }
        if v.is_empty() {
            match self.transfer {
                Some(Transfer::Pq) => v.push("HDR10"),
                Some(Transfer::Hlg) => v.push("HLG"),
                None => {}
            }
        }
        v
    }
}

/// Comment lire la première image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Frame {
    /// NAL précédés de leur taille, sur ce nombre d'octets.
    Hevc(usize),
    Av1,
}

/// Lu au plus pour un message SEI, ou au début d'une image AV1.
const MAX_META: u64 = 64 * 1024;
const NAL_SEI: u8 = 39;
const NAL_DV_RPU: u8 = 62;

/// En-tête d'un message HDR10+ (ITU-T T.35) : États-Unis, Samsung,
/// ST 2094-40, application 4.
const HDR10PLUS: [u8; 6] = [0xB5, 0x00, 0x3C, 0x00, 0x01, 0x04];

fn has_hdr10plus(b: &[u8]) -> bool {
    b.windows(HDR10PLUS.len()).any(|w| w == HDR10PLUS)
}

/// Taille des longueurs de NAL d'après la configuration `hvcC`, et ce que
/// disent les messages SEI qu'elle contient.
pub fn hevc_config(hvcc: &[u8], out: &mut VideoHdr) -> Frame {
    let nal_len = hvcc.get(21).map_or(4, |b| (b & 3) as usize + 1);
    // Tableaux de NAL : type, nombre, puis (taille, contenu).
    let mut arrays = || -> Option<()> {
        let mut at = 23;
        for _ in 0..*hvcc.get(22)? {
            let kind = hvcc.get(at)? & 0x3F;
            let n = u16::from_be_bytes([*hvcc.get(at + 1)?, *hvcc.get(at + 2)?]);
            at += 3;
            for _ in 0..n {
                let len = u16::from_be_bytes([*hvcc.get(at)?, *hvcc.get(at + 1)?]) as usize;
                let nal = hvcc.get(at + 2..at + 2 + len)?;
                if kind == NAL_SEI {
                    sei(nal.get(2..)?, out);
                }
                at += 2 + len;
            }
        }
        Some(())
    };
    let _ = arrays();
    Frame::Hevc(nal_len)
}

/// Messages d'un NAL SEI (sans son en-tête de 2 octets).
fn sei(raw: &[u8], out: &mut VideoHdr) {
    // Retire les octets anti-émulation (00 00 03).
    let mut b = Vec::with_capacity(raw.len());
    let mut zeros = 0;
    for &x in raw {
        if zeros >= 2 && x == 3 {
            zeros = 0;
            continue;
        }
        zeros = if x == 0 { zeros + 1 } else { 0 };
        b.push(x);
    }
    let mut at = 0;
    // Type et taille : des octets 0xFF qui s'ajoutent, puis le reste.
    let number = |at: &mut usize| -> Option<usize> {
        let mut v = 0;
        loop {
            let x = *b.get(*at)?;
            *at += 1;
            v += x as usize;
            if x != 0xFF {
                return Some(v);
            }
        }
    };
    // Le dernier octet (0x80) ferme le NAL.
    while at + 2 < b.len() {
        let (Some(kind), Some(len)) = (number(&mut at), number(&mut at)) else {
            return;
        };
        let d = &b[at.min(b.len())..(at + len).min(b.len())];
        match kind {
            4 => out.hdr10plus |= d.starts_with(&HDR10PLUS),
            // Écran de mastering, luminance maximale : du HDR10, si le
            // conteneur n'a pas donné la courbe.
            137 | 144 => {
                out.transfer.get_or_insert(Transfer::Pq);
            }
            // Courbe à préférer : c'est ainsi que le HLG « compatible » s'annonce.
            147 if d.first() == Some(&18) => out.transfer = Some(Transfer::Hlg),
            _ => {}
        }
        at += len;
    }
}

/// Parcourt la première image, sans lire les données d'image elles-mêmes.
pub fn scan_frame(
    f: &mut (impl Read + Seek),
    start: u64,
    len: u64,
    kind: Frame,
    out: &mut VideoHdr,
) {
    let mut read = |at: u64, n: u64| -> Option<Vec<u8>> {
        f.seek(SeekFrom::Start(at)).ok()?;
        let mut b = vec![0u8; n as usize];
        f.read_exact(&mut b).ok()?;
        Some(b)
    };
    let end = start + len;
    match kind {
        Frame::Av1 => {
            // Les métadonnées précèdent l'image.
            if let Some(b) = read(start, len.min(MAX_META)) {
                out.hdr10plus |= has_hdr10plus(&b);
            }
        }
        Frame::Hevc(n) => {
            let mut at = start;
            for _ in 0..1024 {
                if at + n as u64 + 2 > end {
                    break;
                }
                let Some(h) = read(at, n as u64 + 2) else {
                    break;
                };
                let size = h[..n].iter().fold(0u64, |a, b| (a << 8) | *b as u64);
                at += n as u64;
                if size < 2 || at + size > end {
                    break;
                }
                match (h[n] >> 1) & 0x3F {
                    NAL_SEI => {
                        if let Some(b) = read(at + 2, (size - 2).min(MAX_META)) {
                            sei(&b, out);
                        }
                    }
                    NAL_DV_RPU => out.dolby_vision = true,
                    _ => {}
                }
                at += size;
            }
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::io::Cursor;

    pub fn nal(kind: u8, body: &[u8]) -> Vec<u8> {
        let mut v = ((body.len() + 2) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(&[kind << 1, 1]);
        v.extend_from_slice(body);
        v
    }

    /// Message SEI HDR10+ réduit à son en-tête.
    pub fn hdr10plus_sei() -> Vec<u8> {
        let mut b = vec![4, 8];
        b.extend_from_slice(&HDR10PLUS);
        b.extend_from_slice(&[1, 0x40, 0x80]);
        nal(NAL_SEI, &b)
    }

    pub fn dv_rpu() -> Vec<u8> {
        nal(NAL_DV_RPU, &[0x19, 0x08, 0x09])
    }

    fn scan(frame: Vec<u8>, kind: Frame) -> VideoHdr {
        let mut out = VideoHdr::default();
        let len = frame.len() as u64;
        scan_frame(&mut Cursor::new(frame), 0, len, kind, &mut out);
        out
    }

    #[test]
    fn hevc_first_frame() {
        let slice = nal(19, &[0x55; 3000]);
        let v = scan(
            [hdr10plus_sei(), slice.clone(), dv_rpu()].concat(),
            Frame::Hevc(4),
        );
        assert_eq!(v.labels(), ["HDR10+", "Dolby Vision"]);
        // La même suite d'octets dans l'image n'est pas une annonce.
        let fake = nal(19, &HDR10PLUS);
        assert!(scan([fake, slice].concat(), Frame::Hevc(4))
            .labels()
            .is_empty());
    }

    #[test]
    fn sei_messages_in_a_row() {
        // Luminance maximale (144), puis HDR10+ dans le même NAL, avec un
        // octet anti-émulation.
        let mut b = vec![144, 4, 0, 0, 3, 0, 100, 4, 6];
        b.extend_from_slice(&HDR10PLUS);
        b.push(0x80);
        let v = scan(nal(NAL_SEI, &b), Frame::Hevc(4));
        assert_eq!(v.transfer, Some(Transfer::Pq));
        assert!(v.hdr10plus);
        let v = scan(nal(NAL_SEI, &[147, 1, 18, 0x80]), Frame::Hevc(4));
        assert_eq!(v.labels(), ["HLG"]);
    }

    #[test]
    fn damaged_data_is_harmless() {
        let full = [hdr10plus_sei(), dv_rpu()].concat();
        for n in 0..full.len() {
            scan(full[..n].to_vec(), Frame::Hevc(4));
            scan(full[..n].to_vec(), Frame::Hevc(1));
            hevc_config(&full[..n], &mut VideoHdr::default());
            sei(&full[..n], &mut VideoHdr::default());
        }
        sei(&[0xFF; 40], &mut VideoHdr::default());
    }
}
