//! Line input over the USB serial port (type in `espflash monitor`), with echo and backspace.

use esp_hal::{
    Async,
    peripherals::{GPIO3, UART0},
    uart::{Config, UartRx},
};
use esp_println::print;
use heapless::String;

pub const LINE_LEN: usize = 64;

pub struct LineReader {
    rx: UartRx<'static, Async>,
    line: String<LINE_LEN>,
}

impl LineReader {
    /// Takes over receiving on UART0. Logging keeps working: esp-println writes to the TX side.
    pub fn new(uart: UART0<'static>, rx_pin: GPIO3<'static>) -> Self {
        let rx = UartRx::new(uart, Config::default())
            .expect("uart config")
            .with_rx(rx_pin);
        Self {
            rx: rx.into_async(),
            line: String::new(),
        }
    }

    /// Waits for Enter and returns the line, trimmed. Cancel-safe: a partly typed line is kept.
    pub async fn next_line(&mut self) -> String<LINE_LEN> {
        loop {
            // One byte at a time, so nothing typed after the Enter is lost when we return.
            let mut byte = [0; 1];
            if self.rx.read_async(&mut byte).await != Ok(1) {
                continue;
            }

            match byte[0] {
                b'\r' | b'\n' => {
                    print!("\r\n");
                    let line = String::try_from(self.line.trim()).unwrap_or_default();
                    self.line.clear();
                    return line;
                }
                // Backspace / delete
                0x08 | 0x7F => {
                    if self.line.pop().is_some() {
                        print!("\x08 \x08");
                    }
                }
                byte => {
                    if self.line.push(byte as char).is_ok() {
                        print!("{}", byte as char);
                    }
                }
            }
        }
    }
}
