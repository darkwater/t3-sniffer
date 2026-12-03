//! The SSD1306 OLED. What's on it is decided by [`Ui`] (in the host-testable `screen` crate).

use esp_hal::{Async, i2c::master::I2c};
use screen::{Status, Ui};
use ssd1306::{I2CDisplayInterface, Ssd1306Async, mode::BufferedGraphicsModeAsync, prelude::*};

type Driver = Ssd1306Async<
    I2CInterface<I2c<'static, Async>>,
    DisplaySize128x64,
    BufferedGraphicsModeAsync<DisplaySize128x64>,
>;

pub struct Display {
    driver: Driver,
}

impl Display {
    pub async fn new(i2c: I2c<'static, Async>) -> Self {
        let interface = I2CDisplayInterface::new(i2c);
        let mut driver = Ssd1306Async::new(interface, DisplaySize128x64, DisplayRotation::Rotate0)
            .into_buffered_graphics_mode();
        driver.init().await.expect("display init");

        Self { driver }
    }

    /// Draws `ui` as of `now_ms` and sends it to the display.
    pub async fn render(&mut self, ui: &Ui, status: &Status, now_ms: u64) {
        ui.draw(status, now_ms, &mut self.driver).expect("draw to buffer");
        self.driver.flush().await.expect("display flush");
    }
}
