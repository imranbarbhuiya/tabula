//! Reading the virtual display's screen.

use std::{fs, io, path::Path};

use tabula_compositor::arrange::Rect;

/// What is on the virtual display at one moment, as `0xRRGGBB` pixels.
pub struct Screen {
    width: usize,
    height: usize,
    pixels: Vec<u32>,
}

impl Screen {
    /// Reads the framebuffer file Xvfb keeps under `-fbdir`, which is an X window dump: a
    /// header of big-endian words, a colour map, then the pixels as the server holds them.
    pub fn read(path: &Path) -> Result<Self, String> {
        let bytes = fs::read(path).map_err(|err| format!("{}: {err}", path.display()))?;
        let word = |index: usize| {
            let start = index * 4;
            bytes
                .get(start..start + 4)
                .map(|word| u32::from_be_bytes([word[0], word[1], word[2], word[3]]))
                .ok_or_else(|| "the framebuffer file ends inside its header".to_owned())
        };

        let header_bytes = word(0)? as usize;
        let (width, height) = (word(4)? as usize, word(5)? as usize);
        let least_significant_first = word(7)? == 0;
        let (bits_per_pixel, bytes_per_line) = (word(11)?, word(12)? as usize);
        let masks = [word(14)?, word(15)?, word(16)?];
        let colour_map_bytes = word(19)? as usize * 12;
        if word(1)? != 7 || bits_per_pixel != 32 || masks.contains(&0) {
            return Err(format!(
                "expected a version 7 dump with 32 bits per pixel, got version {} with {bits_per_pixel}",
                word(1)?
            ));
        }

        let mut pixels = Vec::with_capacity(width * height);
        for row in 0..height {
            let start = header_bytes + colour_map_bytes + row * bytes_per_line;
            let line = bytes
                .get(start..start + width * 4)
                .ok_or_else(|| "the framebuffer file ends inside its pixels".to_owned())?;
            pixels.extend(line.as_chunks::<4>().0.iter().map(|pixel| {
                let pixel = if least_significant_first {
                    u32::from_le_bytes(*pixel)
                } else {
                    u32::from_be_bytes(*pixel)
                };
                let [red, green, blue] = masks.map(|mask| (pixel & mask) >> mask.trailing_zeros());
                red << 16 | green << 8 | blue
            }));
        }
        Ok(Self {
            width,
            height,
            pixels,
        })
    }

    pub fn size(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    pub fn at(&self, x: usize, y: usize) -> u32 {
        self.pixels[y * self.width + x]
    }

    /// The smallest rectangle holding every pixel of `colour`, if there is one.
    pub fn bounds(&self, colour: u32) -> Option<Rect> {
        let mut found: Option<(usize, usize, usize, usize)> = None;
        for (index, pixel) in self.pixels.iter().enumerate() {
            if *pixel != colour {
                continue;
            }
            let (x, y) = (index % self.width, index / self.width);
            found = Some(match found {
                None => (x, y, x, y),
                Some((left, top, right, bottom)) => (left.min(x), top, right.max(x), bottom.max(y)),
            });
        }
        found.map(|(left, top, right, bottom)| Rect {
            x: left as i32,
            y: top as i32,
            w: (right - left + 1) as i32,
            h: (bottom - top + 1) as i32,
        })
    }

    /// Checks that the pixels of `colour` span exactly `rect`.
    pub fn shows(&self, name: &str, colour: u32, rect: Rect) -> Result<(), String> {
        match self.bounds(colour) {
            Some(found) if found == rect => Ok(()),
            Some(found) => Err(format!(
                "{name} (#{colour:06x}) should span {rect:?} but spans {found:?}"
            )),
            None => Err(format!(
                "{name} (#{colour:06x}) should span {rect:?} but is not on screen"
            )),
        }
    }

    /// Checks that no pixel has `colour`.
    pub fn lacks(&self, name: &str, colour: u32) -> Result<(), String> {
        match self.bounds(colour) {
            None => Ok(()),
            Some(found) => Err(format!(
                "{name} (#{colour:06x}) should not be on screen but spans {found:?}"
            )),
        }
    }

    /// Checks the colour of one pixel.
    pub fn has(&self, name: &str, colour: u32, x: usize, y: usize) -> Result<(), String> {
        let found = self.at(x, y);
        if found == colour {
            Ok(())
        } else {
            Err(format!(
                "the pixel at {x},{y} should be {name} (#{colour:06x}) but is #{found:06x}"
            ))
        }
    }

    /// Writes the screen as a binary PPM image.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let mut image = format!("P6\n{} {}\n255\n", self.width, self.height).into_bytes();
        for pixel in &self.pixels {
            image.extend_from_slice(&pixel.to_be_bytes()[1..]);
        }
        fs::write(path, image)
    }
}
