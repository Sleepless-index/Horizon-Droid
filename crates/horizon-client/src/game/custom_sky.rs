use super::*;
use horizon_client::custom_sky::{Conditions, Weather};

#[derive(Default)]
pub(super) struct CustomSkyView {
    state: horizon_client::custom_sky::State,
    last: Option<std::time::Instant>,
    uploaded: Option<usize>,
}

impl Game<'_> {
    pub(super) fn custom_sky_frame(
        &mut self,
        camera: [f64; 3],
        sky: &horizon_client::environment::Sky,
        (rain, thunder): (f32, f32),
        title: bool,
    ) {
        let layers = self.pack.custom_sky.clone();
        let Some(renderer) = self.renderer.as_mut() else {
            return;
        };
        let current = Arc::as_ptr(&layers) as *const () as usize;
        if self.custom_sky.uploaded != Some(current) {
            renderer.set_custom_sky(&*layers);
            self.custom_sky.uploaded = Some(current);
        }
        let mut draws = std::mem::take(renderer.custom_sky_draws());
        draws.clear();
        let world = match self.dim {
            Dim::Overworld => Some(0),
            Dim::End => Some(1),
            Dim::Nether => None,
        };
        let now = std::time::Instant::now();
        let seconds = self
            .custom_sky
            .last
            .replace(now)
            .map_or(0.0, |t| now.duration_since(t).as_secs_f32());
        if let Some(world) = world.filter(|&w| !title && self.settings.horizon.sky && layers.has(w))
        {
            let mut state = std::mem::take(&mut self.custom_sky.state);
            let weather = if thunder > 0.9 && rain > 0.2 {
                Weather::Thunder
            } else if rain > 0.2 {
                Weather::Rain
            } else {
                Weather::Clear
            };
            let conditions = Conditions {
                day_time: self.view_day_time(),
                weather,
                biome: self.biome_at(camera),
                y: camera[1].floor() as i32,
            };
            layers.draws(
                world,
                &conditions,
                sky.sun_angle / 360.0,
                seconds,
                &mut state,
                &mut draws,
            );
            self.custom_sky.state = state;
        }
        if let Some(renderer) = self.renderer.as_mut() {
            *renderer.custom_sky_draws() = draws;
        }
    }
}
