//! The thread that paints the strokes behind the menu: their pigment once,
//! their colors each time the appearance changes. Apart from the menu thread,
//! so neither makes the laser wait.

use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};

use snail_openxr_client::OverlayImage;
use snail_ui::{Appearance, Pigment, Stroke};

/// The three strokes in one appearance, in the order of [`Stroke::ALL`].
pub(crate) type StrokeImages = [Arc<OverlayImage>; 3];

/// Handle of the XR thread. The thread ends when it is dropped.
pub(crate) struct Strokes {
    wanted: Sender<Appearance>,
    painted: Arc<Mutex<Option<StrokeImages>>>,
}

impl Strokes {
    pub(crate) fn spawn(appearance: Appearance) -> std::io::Result<Self> {
        let (wanted, requests) = mpsc::channel();
        let painted = Arc::new(Mutex::new(None));
        let out = painted.clone();
        std::thread::Builder::new()
            .name("snailxr-strokes".to_owned())
            .spawn(move || run(appearance, &requests, &out))?;
        Ok(Self { wanted, painted })
    }

    pub(crate) fn show(&self, appearance: Appearance) {
        let _ = self.wanted.send(appearance);
    }

    /// The last ones painted.
    pub(crate) fn images(&self) -> Option<StrokeImages> {
        self.painted
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

fn run(
    mut appearance: Appearance,
    requests: &Receiver<Appearance>,
    out: &Mutex<Option<StrokeImages>>,
) {
    let started = std::time::Instant::now();
    let pigments = Stroke::ALL.map(Pigment::new);
    log::info!("SnailXR menu strokes computed in {:?}", started.elapsed());
    let mut revision = 0;
    loop {
        revision += 1;
        let skin = appearance.skin();
        let images = pigments.each_ref().map(|pigment| {
            let canvas = pigment.paint(&skin);
            Arc::new(OverlayImage {
                width: canvas.width(),
                height: canvas.height(),
                revision,
                rgba: canvas.as_bytes().to_vec(),
            })
        });
        *out.lock().unwrap_or_else(PoisonError::into_inner) = Some(images);
        let Ok(next) = requests.recv() else {
            return;
        };
        // Only the last of several quick clicks matters.
        appearance = requests.try_iter().last().unwrap_or(next);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait(strokes: &Strokes, revision: u64) -> StrokeImages {
        for _ in 0..1_000 {
            if let Some(images) = strokes
                .images()
                .filter(|images| images[0].revision >= revision)
            {
                return images;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!("the strokes were not painted");
    }

    #[test]
    fn paints_the_strokes_and_follows_the_appearance() {
        let strokes = Strokes::spawn(Appearance::Nacar).unwrap();
        let first = wait(&strokes, 1);
        for (image, stroke) in first.iter().zip(Stroke::ALL) {
            assert_eq!((image.width, image.height), stroke.size());
            assert!(image
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| pixel[3] > 200));
        }
        strokes.show(Appearance::Azul);
        strokes.show(Appearance::Rojo);
        let mut last = wait(&strokes, 2);
        for _ in 0..100 {
            std::thread::sleep(std::time::Duration::from_millis(10));
            last = strokes.images().unwrap();
        }
        let red = Pigment::new(Stroke::Row).paint(&Appearance::Rojo.skin());
        assert!(last[2].rgba == red.as_bytes(), "ends on the last one asked");
    }
}
