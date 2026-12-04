//! Dev tool: lays images out in a grid so a batch can be checked at a glance.
//! Transparent areas show as a checkerboard.
//!
//!     cargo run --release -p headshot-cli --example contact_sheet -- <out.png> <columns> <cell> <images...>

use anyhow::{Context, Result, bail};
use image::imageops::{self, FilterType};
use image::{Rgba, RgbaImage};

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [output, columns, cell, inputs @ ..] = args.as_slice() else {
        bail!("usage: contact_sheet <out.png> <columns> <cell-size> <images...>");
    };
    if inputs.is_empty() {
        bail!("no images given");
    }
    let columns: u32 = columns.parse().context("columns")?;
    let cell: u32 = cell.parse().context("cell size")?;
    let gap = 8;
    let rows = (inputs.len() as u32).div_ceil(columns);
    let mut sheet = RgbaImage::from_pixel(
        columns * (cell + gap) + gap,
        rows * (cell + gap) + gap,
        Rgba([40, 40, 40, 255]),
    );

    for (i, path) in inputs.iter().enumerate() {
        let image = image::open(path)
            .with_context(|| path.clone())?
            .into_rgba8();
        let fitted = imageops::resize(
            &image,
            cell.min(cell * image.width() / image.height().max(1))
                .max(1),
            cell.min(cell * image.height() / image.width().max(1))
                .max(1),
            FilterType::Triangle,
        );
        let (col, row) = (i as u32 % columns, i as u32 / columns);
        let (x0, y0) = (gap + col * (cell + gap), gap + row * (cell + gap));
        let mut tile = checkerboard(cell);
        let (ox, oy) = ((cell - fitted.width()) / 2, (cell - fitted.height()) / 2);
        imageops::overlay(&mut tile, &fitted, ox.into(), oy.into());
        imageops::replace(&mut sheet, &tile, x0.into(), y0.into());
    }
    sheet.save(output).with_context(|| output.clone())?;
    Ok(())
}

fn checkerboard(size: u32) -> RgbaImage {
    RgbaImage::from_fn(size, size, |x, y| {
        let light = ((x / 12) + (y / 12)) % 2 == 0;
        let v = if light { 205 } else { 175 };
        Rgba([v, v, v, 255])
    })
}
