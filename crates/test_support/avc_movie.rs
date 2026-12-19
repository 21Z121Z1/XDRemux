//! Structural QuickTime sample for the media writer and CLI publication tests.
use xdremux_format::{isobmff::make_box, FourCC, Result};

fn atom(kind: &[u8; 4], data: &[u8]) -> Result<Vec<u8>> {
    make_box(FourCC::new(*kind), data)
}

fn boxed(kind: &[u8; 4], data: Vec<u8>) -> Vec<u8> {
    atom(kind, &data).unwrap()
}

fn numbers(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|n| n.to_be_bytes()).collect()
}

// Structural fixture. Three opaque video samples in decode order 0,2,1
// have composition times 20,60,40. A single edit starts at media tick 20.
pub fn movie(edit: u32, offset: u32) -> Vec<u8> {
    let ftyp = atom(b"ftyp", b"qt  \0\0\0\0qt  ").unwrap();
    let mut config = vec![0; 78];
    config[7] = 1;
    config[24..28].copy_from_slice(&[7, 128, 4, 56]);
    config.extend(
        atom(
            b"avcC",
            &[
                1, 100, 0, 40, 255, 225, 0, 4, 0x67, 100, 0, 40, 1, 0, 1, 0x68,
            ],
        )
        .unwrap(),
    );
    let stsd = boxed(b"stsd", [numbers(&[0, 1]), boxed(b"avc1", config)].concat());
    let tables = boxed(
        b"stbl",
        [
            stsd,
            boxed(b"stts", numbers(&[0, 1, 3, 20])),
            boxed(b"ctts", numbers(&[0, 3, 1, 20, 1, 40, 1, 0])),
            boxed(b"stsc", numbers(&[0, 1, 1, 3, 1])),
            boxed(b"stsz", numbers(&[0, 2, 3])),
            boxed(b"stco", numbers(&[0, 1, offset])),
        ]
        .concat(),
    );
    let dref = boxed(
        b"dref",
        [numbers(&[0, 1]), boxed(b"url ", numbers(&[1]))].concat(),
    );
    let info = boxed(b"minf", [boxed(b"dinf", dref), tables].concat());
    let mdhd = boxed(b"mdhd", numbers(&[0, 0, 0, 600, 60, 0]));
    let mdia = boxed(
        b"mdia",
        [
            mdhd,
            boxed(
                b"hdlr",
                [vec![0; 4], b"mhlrvide".to_vec(), vec![0; 13]].concat(),
            ),
            info,
        ]
        .concat(),
    );
    let edts = boxed(b"edts", boxed(b"elst", numbers(&[0, 1, 100, edit, 65536])));
    let track = boxed(
        b"tkhd",
        numbers(&[
            3,
            0,
            0,
            7,
            0,
            100,
            0,
            0,
            0,
            0,
            65536,
            0,
            0,
            0,
            65536,
            0,
            0,
            0,
            1 << 30,
            1920 << 16,
            1080 << 16,
        ]),
    );
    let mut header = numbers(&[0, 0, 0, 1000, 100]);
    header.resize(100, 0);
    let moov = boxed(
        b"moov",
        [
            boxed(b"mvhd", header),
            boxed(b"trak", [track, edts, mdia].concat()),
        ]
        .concat(),
    );
    [ftyp, atom(b"mdat", b"aabbcc").unwrap(), moov].concat()
}
