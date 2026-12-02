//! The SSD1306 OLED. What's on it is described by [`Screen`] (in the host-testable `screen` crate).

use esp_hal::{Async, i2c::master::I2c};
use screen::Screen;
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

    /// Replaces whatever is on the display with `screen`.
    pub async fn show(&mut self, screen: &Screen) {
        screen.draw(&mut self.driver).expect("draw to buffer");
        self.driver.flush().await.expect("display flush");
    }
}
