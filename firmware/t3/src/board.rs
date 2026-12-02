//! LilyGO T3 LoRa32 V1.6.1: what's wired where. Pins are listed in the README.

use embassy_time::{Duration, Timer};
use embedded_hal_bus::spi::{ExclusiveDevice, NoDelay};
use esp_hal::{
    Blocking,
    clock::CpuClock,
    gpio::{Input, InputConfig, Level, Output, OutputConfig},
    i2c::master::{Config as I2cConfig, I2c},
    peripherals::{ADC1, BT, GPIO3, GPIO32, RNG, UART0},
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

pub struct Board {
    pub display: Display,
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
}

impl Board {
    /// Sets up logging, the heap, the clock, Embassy, the display and the radio.
    pub async fn init() -> Self {
        esp_println::logger::init_logger_from_env();
        esp_alloc::heap_allocator!(size: 64 * 1024);
        // The second-stage bootloader's RAM, free once the app runs; the BLE stack needs room.
        esp_alloc::heap_allocator!(#[unsafe(link_section = ".dram2_uninit")] size: 98_767);

        let config = esp_hal::Config::default().with_cpu_clock(CpuClock::_240MHz);
        let p = esp_hal::init(config);

        let timg0 = TimerGroup::new(p.TIMG0);
        esp_rtos::start(timg0.timer0, p.FROM_CPU_INTR0);

        let i2c = I2c::new(p.I2C0, I2cConfig::default().with_frequency(Rate::from_khz(400)))
            .expect("i2c config")
            .with_sda(p.GPIO21)
            .with_scl(p.GPIO22)
            .into_async();
        let display = Display::new(i2c).await;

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
        }
    }
}
