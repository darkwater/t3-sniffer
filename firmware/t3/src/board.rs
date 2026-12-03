//! LilyGO T3 LoRa32 V1.6.1: what's wired where. Pins are listed in the README.

use embassy_time::{Duration, Timer};
use embedded_hal_bus::spi::{ExclusiveDevice, NoDelay};
use esp_hal::{
    Blocking,
    clock::CpuClock,
    gpio::{Input, InputConfig, Level, Output, OutputConfig},
    i2c::master::{Config as I2cConfig, I2c},
    peripherals::{ADC1, BT, CPU_CTRL, FROM_CPU_INTR1, GPIO3, GPIO21, GPIO22, GPIO32, I2C0, RNG, UART0},
    spi::master::{Config as SpiConfig, Spi},
    time::Rate,
    timer::timg::TimerGroup,
};

use crate::{
    display::Display,
    sx1276::{RadioConfig, Sx1276},
};

/// What [`Board::init`] sets the CPU to; also the rate of the cycle counter.
pub const CPU_HZ: u32 = 240_000_000;

pub type Radio =
    Sx1276<ExclusiveDevice<Spi<'static, Blocking>, Output<'static>, NoDelay>, Input<'static>>;

/// The OLED's I2C bus, for [`Display::init`] on whichever core is to drive it (its interrupt
/// gets bound to that core).
pub struct DisplayPins {
    pub i2c: I2C0<'static>,
    pub sda: GPIO21<'static>,
    pub scl: GPIO22<'static>,
}

impl Display {
    pub async fn init(pins: DisplayPins) -> Self {
        let i2c = I2c::new(pins.i2c, I2cConfig::default().with_frequency(Rate::from_khz(400)))
            .expect("i2c config")
            .with_sda(pins.sda)
            .with_scl(pins.scl)
            .into_async();
        Display::new(i2c).await
    }
}

pub struct Board {
    pub display: DisplayPins,
    /// Initialized for io-homecontrol 1W, in standby.
    pub radio: Radio,
    /// The radio's demodulated data output in continuous mode.
    pub radio_dio2: GPIO32<'static>,
    /// Held high; dropping it could let the radio fall back into reset.
    _radio_reset: Output<'static>,

    // Left for the binaries to use as they like.
    pub uart0: UART0<'static>,
    pub uart0_rx: GPIO3<'static>,
    pub rng: RNG<'static>,
    pub adc1: ADC1<'static>,
    pub bt: BT<'static>,
    pub cpu_ctrl: CPU_CTRL<'static>,
    pub from_cpu_intr1: FROM_CPU_INTR1<'static>,
    /// The microSD slot's SPI bus, at 400 kHz for card initialization; raise it after.
    pub sd_spi: Spi<'static, Blocking>,
    /// The card's chip select, high (deselected).
    pub sd_cs: Output<'static>,
    /// The green LED, off.
    pub led: Output<'static>,
}

impl Board {
    /// Sets up logging, the heap, the clock, Embassy and the radio.
    pub async fn init() -> Self {
        esp_println::logger::init_logger_from_env();
        esp_alloc::heap_allocator!(size: 64 * 1024);
        // The second-stage bootloader's RAM, free once the app runs; the BLE stack needs room.
        esp_alloc::heap_allocator!(#[unsafe(link_section = ".dram2_uninit")] size: 98_767);

        let config = esp_hal::Config::default().with_cpu_clock(CpuClock::_240MHz);
        let p = esp_hal::init(config);

        let timg0 = TimerGroup::new(p.TIMG0);
        esp_rtos::start(timg0.timer0, p.FROM_CPU_INTR0);

        let display = DisplayPins {
            i2c: p.I2C0,
            sda: p.GPIO21,
            scl: p.GPIO22,
        };

        let spi = Spi::new(p.SPI2, SpiConfig::default().with_frequency(Rate::from_mhz(4)))
            .expect("spi config")
            .with_sck(p.GPIO5)
            .with_mosi(p.GPIO27)
            .with_miso(p.GPIO19);
        let cs = Output::new(p.GPIO18, Level::High, OutputConfig::default());
        let spi = ExclusiveDevice::new_no_delay(spi, cs).expect("spi device");
        let dio0 = Input::new(p.GPIO26, InputConfig::default());

        let mut rst = Output::new(p.GPIO23, Level::Low, OutputConfig::default());
        Timer::after(Duration::from_millis(1)).await;
        rst.set_high();
        Timer::after(Duration::from_millis(10)).await;

        let mut radio = Sx1276::new(spi, dio0);
        let version = radio.version();
        log::info!("SX1276 version: {version:#04x}");
        assert_eq!(version, 0x12, "SX1276 not found");
        radio.init(&RadioConfig::IOHOME_1W);

        let sd_spi = Spi::new(p.SPI3, SpiConfig::default().with_frequency(Rate::from_khz(400)))
            .expect("sd spi config")
            .with_sck(p.GPIO14)
            .with_mosi(p.GPIO15)
            .with_miso(p.GPIO2);
        let sd_cs = Output::new(p.GPIO13, Level::High, OutputConfig::default());
        let led = Output::new(p.GPIO25, Level::Low, OutputConfig::default());

        Self {
            display,
            radio,
            radio_dio2: p.GPIO32,
            _radio_reset: rst,
            uart0: p.UART0,
            uart0_rx: p.GPIO3,
            rng: p.RNG,
            adc1: p.ADC1,
            bt: p.BT,
            cpu_ctrl: p.CPU_CTRL,
            from_cpu_intr1: p.FROM_CPU_INTR1,
            sd_spi,
            sd_cs,
            led,
        }
    }
}
