//! Minimal SX1276 FSK/OOK driver.
//!
//! Two data modes ([`DataMode`]):
//!
//! - io-homecontrol packets. Register values taken from laberning/home_io_control
//!   (`radio_sx1276.cpp`). In IoHomeOn mode the chip handles the io-homecontrol framing
//!   (UART-style bytes, CRC) itself, so the FIFO contains a bare frame from CTRL0 up to the end
//!   of the data.
//! - Continuous: no packet handling and no bit synchronizer; the demodulated signal comes out
//!   raw on DIO2, and DIO0 goes high once the RSSI crosses [`Sx1276::set_rssi_threshold`].

use embassy_time::{Duration, with_timeout};
use embedded_hal::{digital::InputPin, spi::SpiDevice};
use embedded_hal_async::digital::Wait;

const FXOSC: u64 = 32_000_000;
/// The IoHomeOn coder sends each preamble byte as 10 bit periods (UART framing).
const BITS_PER_PREAMBLE_BYTE: u64 = 10;

const REG_FIFO: u8 = 0x00;
const REG_OP_MODE: u8 = 0x01;
const REG_BITRATE_MSB: u8 = 0x02;
const REG_FDEV_MSB: u8 = 0x04;
const REG_FRF_MSB: u8 = 0x06;
const REG_PA_CONFIG: u8 = 0x09;
const REG_PA_RAMP: u8 = 0x0A;
const REG_OCP: u8 = 0x0B;
const REG_LNA: u8 = 0x0C;
const REG_RX_CONFIG: u8 = 0x0D;
const REG_RSSI_THRESH: u8 = 0x10;
const REG_RSSI_VALUE: u8 = 0x11;
const REG_RX_BW: u8 = 0x12;
const REG_AFC_BW: u8 = 0x13;
const REG_OOK_PEAK: u8 = 0x14;
const REG_PREAMBLE_DETECT: u8 = 0x1F;
const REG_PREAMBLE_MSB: u8 = 0x25;
const REG_SYNC_CONFIG: u8 = 0x27;
const REG_SYNC_VALUE1: u8 = 0x28;
const REG_PACKET_CONFIG1: u8 = 0x30;
const REG_PACKET_CONFIG2: u8 = 0x31;
const REG_PAYLOAD_LENGTH: u8 = 0x32;
const REG_FIFO_THRESH: u8 = 0x35;
const REG_IMAGE_CAL: u8 = 0x3B;
const REG_IRQ_FLAGS2: u8 = 0x3F;
const REG_DIO_MAPPING1: u8 = 0x40;
const REG_VERSION: u8 = 0x42;

const MODE_SLEEP: u8 = 0x00;
const MODE_STDBY: u8 = 0x01;
const MODE_TX: u8 = 0x03;
const MODE_RX: u8 = 0x05;

const OP_MODE_OOK: u8 = 0x20;

/// RegRxConfig: restart the receiver after a frequency change.
const RX_RESTART_WITH_PLL_LOCK: u8 = 0x20;

const IRQ2_FIFO_EMPTY: u8 = 0x40;
const IRQ2_FIFO_OVERRUN: u8 = 0x10;

/// PA_BOOST at 14 dBm, the limit for the 868.7–869.2 MHz sub-band (25 mW ERP).
const PA_CONFIG: u8 = 0x80 | (14 - 2);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Modulation {
    Fsk,
    Ook,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DataMode {
    /// io-homecontrol packets through the FIFO: [`Sx1276::receive`], [`Sx1276::transmit`].
    IoHome,
    /// Raw demodulated data on DIO2, DIO0 = RSSI above threshold. `agc` off keeps the LNA at
    /// maximum gain, which makes RSSI readings comparable across frequencies.
    Continuous { agc: bool },
}

#[derive(Clone, Copy, Debug)]
pub struct RadioConfig {
    pub freq_hz: u32,
    pub modulation: Modulation,
    pub bitrate: u32,
    /// FSK frequency deviation (TX only).
    pub fdev_hz: u32,
    /// Single-sideband receiver bandwidth; rounded up to the nearest available setting
    /// (2.6–250 kHz).
    pub rx_bw_hz: u32,
    pub mode: DataMode,
}

impl RadioConfig {
    /// io-homecontrol 1W: FSK, 38.4 kbps, 19.2 kHz deviation, channel 2.
    pub const IOHOME_1W: Self = Self {
        freq_hz: 868_950_000,
        modulation: Modulation::Fsk,
        bitrate: 38_400,
        fdev_hz: 19_200,
        rx_bw_hz: 41_666,
        mode: DataMode::IoHome,
    };
}

pub struct Sx1276<SPI, DIO0> {
    spi: SPI,
    /// IoHome: PayloadReady in RX, PacketSent in TX. Continuous: RSSI above threshold
    /// (latched until the receiver restarts).
    dio0: DIO0,
    /// RegOpMode without the mode bits.
    op_mode: u8,
    /// RegRxConfig without the restart bits.
    rx_config: u8,
    bitrate: u32,
}

impl<SPI: SpiDevice, DIO0: Wait + InputPin> Sx1276<SPI, DIO0> {
    /// The caller must have pulsed RST before this.
    pub fn new(spi: SPI, dio0: DIO0) -> Self {
        Self {
            spi,
            dio0,
            op_mode: 0,
            rx_config: 0,
            bitrate: 0,
        }
    }

    /// Should be 0x12.
    pub fn version(&mut self) -> u8 {
        self.read(REG_VERSION)
    }

    /// Configures everything from scratch; can be called again to switch configurations.
    /// Leaves the chip in standby; call [`Self::listen`] or [`Self::transmit`] next.
    pub fn init(&mut self, config: &RadioConfig) {
        self.op_mode = match config.modulation {
            Modulation::Fsk => 0,
            Modulation::Ook => OP_MODE_OOK,
        };
        // FSK/OOK (vs LoRa) can only be selected in sleep
        self.write(REG_OP_MODE, self.op_mode | MODE_SLEEP);
        self.write(REG_OP_MODE, self.op_mode | MODE_STDBY);

        self.set_frequency(config.freq_hz);

        // Recalibrate the receiver for this band; power-on calibration is done at 434 MHz.
        self.write(REG_IMAGE_CAL, 0x40);
        while self.read(REG_IMAGE_CAL) & 0x20 != 0 {}

        self.bitrate = config.bitrate;
        let br = FXOSC / config.bitrate as u64;
        self.write(REG_BITRATE_MSB, (br >> 8) as u8);
        self.write(REG_BITRATE_MSB + 1, br as u8);

        let fdev = ((config.fdev_hz as u64) << 19) / FXOSC;
        self.write(REG_FDEV_MSB, (fdev >> 8) as u8);
        self.write(REG_FDEV_MSB + 1, fdev as u8);

        // RX
        let rx_bw = rx_bw_register(config.rx_bw_hz);
        self.write(REG_RX_BW, rx_bw);
        self.write(REG_AFC_BW, rx_bw);
        self.write(REG_LNA, 0x23); // max gain, LNA boost
        self.write(REG_PREAMBLE_DETECT, 0xAA); // on, 2 bytes, tolerance 10

        // TX
        self.write(REG_PA_CONFIG, PA_CONFIG);
        self.write(REG_PA_RAMP, 0x2D); // Gaussian BT=1.0, 15 µs ramp
        self.write(REG_OCP, 0x3B); // over-current protection on, 240 mA
        self.write(REG_FIFO_THRESH, 0x80); // start TX as soon as the FIFO isn't empty

        match config.mode {
            DataMode::IoHome => {
                self.rx_config = 0x9E; // restart on collision, AFC + AGC auto, trigger on preamble
                self.write(REG_OOK_PEAK, 0x28); // bit synchronizer on (reset value)
                self.write(REG_SYNC_CONFIG, 0x52); // auto restart RX, sync on
                self.write(REG_SYNC_VALUE1, 0x55);
                self.write(REG_SYNC_VALUE1 + 1, 0xFF);
                self.write(REG_SYNC_VALUE1 + 2, 0x33);
                self.write(REG_PACKET_CONFIG1, 0x90); // variable length, CRC on (CCITT)
                self.write(REG_PACKET_CONFIG2, 0x70); // packet mode, IoHomeOn, IoHomePowerFrame
                self.write(REG_PAYLOAD_LENGTH, 0xFF);
                self.write(REG_DIO_MAPPING1, 0x00); // DIO0: PayloadReady / PacketSent
            }
            DataMode::Continuous { agc } => {
                // AGC triggered by the RSSI interrupt, or none (LNA stays at RegLna's gain)
                self.rx_config = if agc { 0x09 } else { 0x00 };
                self.write(REG_OOK_PEAK, 0x08); // bit synchronizer off, peak OOK threshold
                self.write(REG_SYNC_CONFIG, 0x00);
                self.write(REG_PACKET_CONFIG2, 0x00); // continuous mode
                self.write(REG_DIO_MAPPING1, 0x40); // DIO0: Rssi, DIO1: Dclk, DIO2: Data
            }
        }
        self.write(REG_RX_CONFIG, self.rx_config);
    }

    pub fn listen(&mut self) {
        self.write(REG_OP_MODE, self.op_mode | MODE_RX);
    }

    /// Leaves and re-enters RX, which also clears the latched RSSI interrupt.
    pub fn relisten(&mut self) {
        self.write(REG_OP_MODE, self.op_mode | MODE_STDBY);
        self.write(REG_OP_MODE, self.op_mode | MODE_RX);
    }

    /// Changes frequency while listening. The PLL needs ~100 µs to lock, and the RSSI a little
    /// longer to settle.
    pub fn retune(&mut self, hz: u32) {
        self.set_frequency(hz);
        self.write(REG_RX_CONFIG, self.rx_config | RX_RESTART_WITH_PLL_LOCK);
    }

    /// Continuous mode: changes the receiver bandwidth and AGC while listening (much quicker
    /// than [`Self::init`]), then restarts the receiver like [`Self::retune`].
    pub fn set_continuous(&mut self, rx_bw_hz: u32, agc: bool) {
        let rx_bw = rx_bw_register(rx_bw_hz);
        self.write(REG_RX_BW, rx_bw);
        self.write(REG_AFC_BW, rx_bw);
        self.rx_config = if agc { 0x09 } else { 0x00 };
        self.write(REG_RX_CONFIG, self.rx_config | RX_RESTART_WITH_PLL_LOCK);
    }

    /// Current RSSI in dBm (0.5 dB resolution, truncated). Must be listening.
    pub fn rssi(&mut self) -> i16 {
        -(self.read(REG_RSSI_VALUE) as i16) / 2
    }

    /// Continuous mode: DIO0 goes high when the RSSI reaches `dbm` (-127.5–0).
    pub fn set_rssi_threshold(&mut self, dbm: i16) {
        self.write(REG_RSSI_THRESH, (-dbm * 2).clamp(0, 255) as u8);
    }

    /// Continuous mode: waits until the RSSI has crossed the threshold since the last
    /// [`Self::relisten`]. Cancel-safe.
    pub async fn wait_rssi(&mut self) {
        self.dio0.wait_for_high().await.expect("dio0");
    }

    /// Waits for a frame and copies it into `buf`. Must be listening. Cancel-safe.
    pub async fn receive(&mut self, buf: &mut [u8]) -> usize {
        self.dio0.wait_for_high().await.expect("dio0");

        let mut len = 0;
        while len < buf.len() && self.read(REG_IRQ_FLAGS2) & IRQ2_FIFO_EMPTY == 0 {
            buf[len] = self.read(REG_FIFO);
            len += 1;
        }
        len
    }

    /// Sends one frame (CTRL0 up to the end of the data) after `preamble`, then goes to standby.
    pub async fn transmit(&mut self, frame: &[u8], preamble: Duration) {
        self.write(REG_OP_MODE, self.op_mode | MODE_STDBY);
        self.write(REG_IRQ_FLAGS2, IRQ2_FIFO_OVERRUN); // also clears the FIFO

        let preamble_bytes =
            preamble.as_micros() * self.bitrate as u64 / BITS_PER_PREAMBLE_BYTE / 1_000_000;
        let preamble_bytes = preamble_bytes.min(u16::MAX as u64) as u16;
        self.write(REG_PREAMBLE_MSB, (preamble_bytes >> 8) as u8);
        self.write(REG_PREAMBLE_MSB + 1, preamble_bytes as u8);

        for &byte in frame {
            self.write(REG_FIFO, byte);
        }

        self.write(REG_OP_MODE, self.op_mode | MODE_TX);

        // Air time is preamble + ~10 ms; the timeout only guards against a wiring problem.
        let timeout = preamble + Duration::from_millis(100);
        if with_timeout(timeout, self.dio0.wait_for_high())
            .await
            .is_err()
        {
            log::warn!("SX1276: TX timed out");
        }

        self.write(REG_OP_MODE, self.op_mode | MODE_STDBY);
    }

    pub fn set_frequency(&mut self, hz: u32) {
        let frf = ((hz as u64) << 19) / FXOSC;
        self.write(REG_FRF_MSB, (frf >> 16) as u8);
        self.write(REG_FRF_MSB + 1, (frf >> 8) as u8);
        self.write(REG_FRF_MSB + 2, frf as u8);
    }

    fn read(&mut self, reg: u8) -> u8 {
        let mut buf = [reg & 0x7F, 0];
        self.spi.transfer_in_place(&mut buf).expect("spi read");
        buf[1]
    }

    fn write(&mut self, reg: u8, value: u8) {
        self.spi.write(&[reg | 0x80, value]).expect("spi write");
    }
}

/// RegRxBw value for the narrowest bandwidth of at least `hz` (single-sideband):
/// FXOSC / (mant × 2^(exp + 2)), mant ∈ {16, 20, 24}, exp ∈ 1..=7.
fn rx_bw_register(hz: u32) -> u8 {
    let mut best = (u64::MAX, 0x01); // 250 kHz if nothing is wide enough
    for exp in 1..=7u8 {
        for (code, mant) in [(0u8, 16u64), (1, 20), (2, 24)] {
            let bw = FXOSC / (mant << (exp + 2));
            if bw >= hz as u64 && bw < best.0 {
                best = (bw, (code << 3) | exp);
            }
        }
    }
    best.1
}

/// Actual single-sideband bandwidth [`RadioConfig::rx_bw_hz`] ends up at.
pub fn rx_bw_actual(hz: u32) -> u32 {
    let reg = rx_bw_register(hz);
    let mant = [16, 20, 24][(reg >> 3) as usize & 3];
    (FXOSC / (mant << ((reg & 7) + 2))) as u32
}
