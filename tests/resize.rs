//! Two solid colours encoded at 10 fps. The first is 96 × 64, then at 2 s
//! the recording switches to 176 × 98. Only the first IDR at the larger size
//! carries its H.264 parameter sets, as in older window recordings.
use enzim_studio::media::Reader;
use std::path::Path;

#[test]
fn seeking_past_a_resize_matches_sequential_playback()
-> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/resized.mkv");
    let mut sequential = Reader::open(&path)?;
    let first = sequential.advance().ok_or("missing first picture")?;
    let later = (0..60)
        .filter_map(|_| sequential.advance())
        .last()
        .ok_or("missing resized picture")?;
    assert_eq!([later.width, later.height], [176, 98]);
    drop(sequential);
    let mut seek = Reader::open(&path)?;
    for (time, expected) in [(6., &later), (1., &first), (7., &later)] {
        let got = seek.at(time).ok_or("missing picture after seek")?;
        assert!((got.time - time).abs() < 0.001);
        assert_eq!([got.width, got.height], [expected.width, expected.height]);
        for ((bytes, stride), (reference, step)) in got.planes().into_iter().zip(expected.planes())
        {
            for (row, want) in bytes
                .chunks(stride as usize)
                .zip(reference.chunks(step as usize))
            {
                let width = got.width as usize;
                assert_eq!(&row[..width], &want[..width]);
            }
        }
    }
    Ok(())
}
