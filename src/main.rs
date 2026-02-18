use std::f32::consts::PI;
use std::thread::sleep;
use std::time::Duration;
use embedded_graphics::mono_font::ascii::FONT_10X20;
use embedded_graphics::mono_font::MonoTextStyle;
use embedded_graphics::prelude::Primitive;
use embedded_graphics::primitives::PrimitiveStyleBuilder;
use embedded_graphics::text::{Alignment, Text};
use embedded_graphics_core::Drawable;
use embedded_graphics_core::pixelcolor::Rgb565;
use embedded_graphics_core::prelude::{DrawTarget, OriginDimensions, Point, RgbColor, Size};
use embedded_graphics_core::primitives::Rectangle;
use esp_idf_svc::eventloop::EspSystemEventLoop;
use esp_idf_svc::hal::gpio::{AnyIOPin, Gpio40, Gpio41, Output, PinDriver, Pull};
use esp_idf_svc::hal::prelude::{Hertz, Peripherals};
use esp_idf_svc::hal::{delay, spi};
use esp_idf_svc::hal::adc::{AdcContConfig, AdcContDriver, AdcMeasurement, Attenuated};
use esp_idf_svc::hal::spi::{SpiDeviceDriver, SpiDriver};
use esp_idf_svc::nvs::{EspDefaultNvsPartition, EspNvs, NvsDefault};
use log::info;
use mipidsi::{Builder, Display};
use mipidsi::interface::SpiInterface;
use mipidsi::models::ST7789;
use mipidsi::options::{ColorInversion, Orientation, Rotation};

fn main() -> anyhow::Result<()> {
    // It is necessary to call this function once. Otherwise, some patches to the runtime
    // implemented by esp-idf-sys might not link properly. See https://github.com/esp-rs/esp-idf-template/issues/71
    esp_idf_svc::sys::link_patches();

    // Bind the log crate to the ESP Logging facilities
    esp_idf_svc::log::EspLogger::initialize_default();

    log::info!("Hello, world!");

    let peripherals = Peripherals::take().expect("Peripherals to be available");

    // Declare all the pins in one spot.
    let mut tft_power = PinDriver::output(peripherals.pins.gpio7).expect("pin to be available");
    let mut tft_rst = PinDriver::output(peripherals.pins.gpio41).expect("to work");
    let mut tft_bl = PinDriver::output(peripherals.pins.gpio45).expect("to work");
    // let tft_dc = peripherals.pins.gpio40;
    let tft_dc: PinDriver<Gpio40, Output> =
        PinDriver::output(peripherals.pins.gpio40).expect("pin to work");
    let tft_cs = peripherals.pins.gpio42;
    let sclk = peripherals.pins.gpio36;
    let sdo = peripherals.pins.gpio35; // Mosi
    let sdi = peripherals.pins.gpio37; // miso

    let co2_sda: AnyIOPin = peripherals.pins.gpio3.into();
    let co2_scl: AnyIOPin = peripherals.pins.gpio4.into();

    let mut d0_button = PinDriver::input(peripherals.pins.gpio0).expect("pin to be available");
    let mut d1_button = PinDriver::input(peripherals.pins.gpio1).expect("pin to be available");
    let mut d2_button = PinDriver::input(peripherals.pins.gpio2).expect("pin to be available");

    // Configure buttons
    d0_button.set_pull(Pull::Up).unwrap();
    d1_button.set_pull(Pull::Down).unwrap();
    d2_button.set_pull(Pull::Down).unwrap();

    // Make sure to configure WiFi before enabling the TFT backlight.
    // Warming up wifi
    log::info!("Putting wifi on standby");

    // Warm up NVS (non-volatile storage)
    let nvs_partition =
        EspDefaultNvsPartition::take().expect("EspDefaultNvsPartition to be available");
    let nvs: EspNvs<NvsDefault> = EspNvs::new(nvs_partition.clone(), "storage", true).unwrap();

    let sys_loop = EspSystemEventLoop::take().expect("EspSystemEventLoop to be available");

    // Warm up display
    tft_power.set_high().expect("tft power to be high");
    tft_rst.set_low().expect("Reset to be low");
    tft_bl.set_high().expect("BL to be high");

    let spi: SpiDeviceDriver<SpiDriver> = spi::SpiDeviceDriver::new_single(
        peripherals.spi2,
        sclk,
        sdo,
        Some(sdi),
        Some(tft_cs),
        &spi::SpiDriverConfig::new().dma(spi::Dma::Disabled),
        &spi::SpiConfig::new().baudrate(Hertz(10_000_000)),
    )
        .expect("SpiDeviceDriver to work");

    let buffer = Box::leak(Box::new([0_u8; 512]));
    let di = SpiInterface::new(spi, tft_dc, buffer);

    let mut display: Display<
        SpiInterface<SpiDeviceDriver<SpiDriver>, PinDriver<Gpio40, Output>>,
        ST7789,
        PinDriver<Gpio41, Output>,
    > = Builder::new(ST7789, di)
        .reset_pin(tft_rst)
        .invert_colors(ColorInversion::Inverted)
        .display_size(135, 240)
        .display_offset(52, 40)
        .orientation(Orientation::new().rotate(Rotation::Deg90))
        .init(&mut delay::Ets)
        .expect("All to initialize");

    log::info!("Display size: {:?}", display.size());
    display.clear(Rgb565::BLACK).expect("Display to clear");

    let style = MonoTextStyle::new(&FONT_10X20, Rgb565::GREEN);
    let draw_position = Point::new(120, 67);
    let text = Text::with_alignment(
        "Sunny Spot Labs\nEqualizer V2",
        draw_position,
        style,
        Alignment::Center,
    );
    text.draw(&mut display).expect("Should have drawn");

    const SAMPLE_RATE: u32 = 44_100;
    const FRAME_COUNT:usize = 128;
    let config = AdcContConfig::default().frames_count(FRAME_COUNT).sample_freq(Hertz(SAMPLE_RATE));
    let adc_1_channel_7 = Attenuated::db11(peripherals.pins.gpio8);
    let mut adc = AdcContDriver::new(peripherals.adc1, &config, adc_1_channel_7).expect("init adccontdriver");
    adc.start().expect("Start ADC continuous driver");
    let mut samples = [AdcMeasurement::default(); 512];
    // let bin_width_hz = SAMPLE_RATE as f32 / FRAME_COUNT as f32;
    // The 1024 is the data points of entry into the FFT.

    let band_hz = 624.0_f32;
    let steps = (20_000.0 / band_hz).round() as usize;
    let mut goertzel_vec : Vec<GoertzelIIR> = Vec::with_capacity(steps);
    pub const VIS_BAND_CENTERS_HZ: [f32; 32] = [
        22.279477, 27.647445, 34.308758, 42.575033,
        52.832966, 65.562423, 81.358886, 100.961314,
        125.286707, 155.473006, 192.932324, 239.417006,
        297.101603, 368.684598, 457.514640, 567.747193,
        704.538930, 874.288963, 1084.938187, 1346.340765,
        1670.725094, 2073.265857, 2572.793890, 3192.677089,
        3961.913557, 4916.488138, 6101.055781, 7571.030499,
        9395.177633, 11658.830694, 14467.883255, 17953.742649,
    ];

    for step in VIS_BAND_CENTERS_HZ {
        let g = GoertzelIIR::new(SAMPLE_RATE, step, 0.99);
        goertzel_vec.push(g);
    }

    const SLEEP_DURATION: Duration = Duration::from_millis(10);

    let mut total_read = 0u64;
    let mut normalized_magnitudes : Vec<f32> = Vec::with_capacity(steps);
    for _ in 0..steps { normalized_magnitudes.push(0.0); }

    const DC_FILTER_ALPHA: f32 = 0.01;
    const PCM_SCALER: f32 = 64.0; // Scales 12-bit to ~16-bit range
    const VISUALIZATION_GAIN: f32 = 120.0;

    // State Variable (Must live outside the main loop to maintain "memory")
    let mut running_dc_bias = 2048.0;

    display.clear(Rgb565::BLACK).expect("Display to clear");

    loop {
        let mut chunks_processed = 0;

        // We want to process roughly ~80 chunks of audio before updating the screen.
        // This allows the filters to accumulate enough energy to be accurate.
        'read_loop: while let Ok(num_read) = adc.read(&mut samples, 10) {

            // 1. CRITICAL FIX: Only look at valid data!
            // The buffer 'samples' is likely 512 long, but 'num_read' might be only 128.
            // If you iterate the whole buffer, you feed zeros/garbage to the filter.
            let valid_data = &samples[0..num_read];

            for sample in valid_data.iter() {
                let raw_val = sample.data() as f32;

                // 2. High-Pass Filter (DC Removal)
                running_dc_bias = running_dc_bias + DC_FILTER_ALPHA * (raw_val - running_dc_bias);
                let centered = raw_val - running_dc_bias;

                // 3. Scale & Clamp
                // We multiply to get it into "Loudness" range of i16, then clamp to avoid wrapping.
                let scaled_signal = (centered * PCM_SCALER);
                let sample_i16 = scaled_signal.clamp(i16::MIN as f32, i16::MAX as f32) as i16;

                // 4. Update Filters
                for g in goertzel_vec.iter_mut() {
                    g.update(sample_i16);
                }
            }

            total_read += num_read as u64;
            chunks_processed += 1;

            if num_read < 512 {
                break 'read_loop;
            }
        }

        // 5. Calculate Magnitudes (ONCE per frame)
        // Only ask for the result when we are ready to draw.
        for (i, g) in goertzel_vec.iter().enumerate() {
            // Use magnitude() directly to see raw values, or normalized() if trusted
            normalized_magnitudes[i] = g.magnitude_normalized() * VISUALIZATION_GAIN;
        }

        // info!("{:?}", normalized_magnitudes);

        // 6. Visualization
        draw_equalizer(&mut display, &normalized_magnitudes).expect("Display to draw");

        // Optional: Log the 10kHz bin (approx index 29 or 30) to debug
        // info!("10kHz: {:.5}", normalized_magnitudes[29]);

        // Note: Sleep creates a "gap" in audio time.
        // The filters might glitch slightly when the next loop starts, but for visuals it's okay.
        sleep(SLEEP_DURATION);
    }
}

/// Draws a 32-band equalizer.
///
/// # Arguments
/// * `display` - The display target (e.g., your ST7789 or ILI9341 driver instance)
/// * `magnitudes` - A slice of 32 normalized values (0.0 to 1.0)
/// Draws the EQ by scaling the current frame's peak to the top of the screen.
///
/// # Arguments
/// * `display`: The display target.
/// * `magnitudes`: Slice of 32 raw magnitudes.
pub fn draw_equalizer<D>(
    display: &mut D,
    magnitudes: &[f32],
) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    const SCREEN_HEIGHT: i32 = 135;
    const BAR_WIDTH: u32 = 5;
    const GAP: u32 = 2;
    const STRIDE: i32 = (BAR_WIDTH + GAP) as i32;
    const START_X: i32 = 8;

    // Prevent "divide by zero" or scaling background noise up to 100%
    // If the loudest sound is below 10.0, we treat 10.0 as the max.
    const NOISE_FLOOR: f32 = 10.0;

    // 1. Find the maximum value in the current slice
    // We use fold because f32 doesn't implement Ord (NaN safety)
    let max_magnitude = magnitudes
        .iter()
        .fold(NOISE_FLOOR, |max, &val| if val > max { val } else { max });

    // 2. Define Styles
    let bar_style = PrimitiveStyleBuilder::new()
        .fill_color(Rgb565::CYAN)
        .build();

    let bg_style = PrimitiveStyleBuilder::new()
        .fill_color(Rgb565::BLACK)
        .build();

    // 3. Draw Loop
    for (i, &val) in magnitudes.iter().enumerate().take(32) {

        // Normalize: Current Value / Max Value of this frame
        let normalized = val / max_magnitude;

        // Clamp to 1.0 just in case floating point math does something weird
        let clamped = normalized.max(0.0).min(1.0);

        // Calculate Pixel Height
        let bar_height = (clamped * SCREEN_HEIGHT as f32) as u32;
        let x_pos = START_X + (i as i32 * STRIDE);

        // Invert Y (Screen 0,0 is top-left)
        let bar_top_y = SCREEN_HEIGHT - bar_height as i32;

        // Draw "Sky" (Eraser) - Clears old high bars
        if bar_top_y > 0 {
            Rectangle::new(
                Point::new(x_pos, 0),
                Size::new(BAR_WIDTH, bar_top_y as u32),
            )
                .into_styled(bg_style)
                .draw(display)?;
        }

        // Draw "Bar"
        if bar_height > 0 {
            Rectangle::new(
                Point::new(x_pos, bar_top_y),
                Size::new(BAR_WIDTH, bar_height),
            )
                .into_styled(bar_style)
                .draw(display)?;
        }
    }

    Ok(())
}

pub struct GoertzelIIR {
    s1: f32,
    s2: f32,
    a1: f32, // 2*r*cos(w0)
    a2: f32, // -r^2,
    coeff: f32,     // = 2*cos(w0)  (for power/mag formula)
    r: f32,         // keep r if you want normalization
}

impl GoertzelIIR {
    pub fn new(fs_hz: u32, target_hz: f32, r: f32) -> Self {
        let fs = fs_hz as f32;
        let w0 = 2.0 * PI * target_hz / fs;
        let c = w0.cos();
        let coeff = 2.0 * c;
        let a1 = 2.0 * r * c;
        let a2 = -r * r;
        Self { s1: 0.0, s2: 0.0, a1, a2, coeff, r }
    }
    /// Feed one i16, get instantaneous magnitude (leaky window).
    pub fn update(&mut self, xi: i16) {
        // let x = (xi as f32) / 32768.0;
        let x = (xi as f32 - 2048.0) / 2048.0;
        let s0 = x + self.a1 * self.s1 + self.a2 * self.s2;
        self.s2 = self.s1;
        self.s1 = s0;
    }
    pub fn reset(&mut self){ self.s1=0.0; self.s2=0.0; }

    pub fn magnitude_normalized(&self) -> f32 {
        // crude but useful: compensate build-up ~ 1/(1-r)
        let mag = (self.s1 * self.s1 + self.s2 * self.s2 - self.coeff * self.s1 * self.s2)
            .max(0.0)
            .sqrt();
        (1.0 - self.r) * mag
    }
}