use embedded_graphics::mono_font::ascii::FONT_10X20;
use embedded_graphics::mono_font::MonoTextStyle;
use embedded_graphics::prelude::Primitive;
use embedded_graphics::primitives::PrimitiveStyleBuilder;
use embedded_graphics::text::{Alignment, Text};
use embedded_graphics_core::pixelcolor::Rgb565;
use embedded_graphics_core::prelude::{DrawTarget, OriginDimensions, Point, RgbColor, Size};
use embedded_graphics_core::primitives::Rectangle;
use embedded_graphics_core::Drawable;
use esp_idf_svc::eventloop::EspSystemEventLoop;
use esp_idf_svc::hal::adc::{AdcContConfig, AdcContDriver, AdcMeasurement, Attenuated};
use esp_idf_svc::hal::gpio::{AnyIOPin, Gpio40, Gpio41, Output, PinDriver, Pull};
use esp_idf_svc::hal::prelude::{Hertz, Peripherals};
use esp_idf_svc::hal::spi::{SpiDeviceDriver, SpiDriver};
use esp_idf_svc::hal::{delay, spi};
use esp_idf_svc::nvs::{EspDefaultNvsPartition, EspNvs, NvsDefault};
use log::info;
use mipidsi::interface::SpiInterface;
use mipidsi::models::ST7789;
use mipidsi::options::{ColorInversion, Orientation, Rotation};
use mipidsi::{Builder, Display};
use std::f32::consts::PI;
use std::thread::sleep;
use std::time::Duration;

fn main() -> anyhow::Result<()> {
    // It is necessary to call this function once. Otherwise, some patches to the runtime
    // implemented by esp-idf-sys might not link properly. See https://github.com/esp-rs/esp-idf-template/issues/71
    esp_idf_svc::sys::link_patches();

    // Bind the log crate to the ESP Logging facilities
    esp_idf_svc::log::EspLogger::initialize_default();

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

    /// Audio processing settings.
    const SAMPLE_RATE: u32 = 44_100;
    /// How many samples the ADC driver will accumulate
    /// via DMA before yielding.
    const FRAME_COUNT: usize = 512;
    /// Center frequencies of the 32 bands in Hz.
    pub const VIS_BAND_CENTERS_HZ: [f32; 32] = [
        22.279477,
        27.647445,
        34.308758,
        42.575033,
        52.832966,
        65.562423,
        81.358886,
        100.961314,
        125.286707,
        155.473006,
        192.932324,
        239.417006,
        297.101603,
        368.684598,
        457.514640,
        567.747193,
        704.538930,
        874.288963,
        1084.938187,
        1346.340765,
        1670.725094,
        2073.265857,
        2572.793890,
        3192.677089,
        3961.913557,
        4916.488138,
        6101.055781,
        7571.030499,
        9395.177633,
        11658.830694,
        14467.883255,
        17953.742649,
    ];
    /// Goertzel r coefficients for each band. Generated via
    /// Constant-Q filter bank.
    pub const VIS_BAND_R_VALUES_44100: [f32; 32] = [
        0.999310, 0.999143, 0.998937, 0.998681, 0.998363, 0.997968, 0.997478, 0.996871, 0.996117,
        0.995182, 0.994022, 0.992583, 0.990797, 0.988581, 0.985831, 0.982420, 0.978190, 0.972943,
        0.966437, 0.958371, 0.948386, 0.936010, 0.920672, 0.901639, 0.878052, 0.848821, 0.812555,
        0.767511, 0.711614, 0.642346, 0.556403, 0.450012,
    ];
    /// How loud the visualization should be.
    const VISUALIZATION_GAIN: f32 = 30.0;
    /// End Settings.
    let config = AdcContConfig::default()
        .frames_count(FRAME_COUNT)
        .sample_freq(Hertz(SAMPLE_RATE));
    let adc_1_channel_7 = Attenuated::db11(peripherals.pins.gpio8);
    let mut adc =
        AdcContDriver::new(peripherals.adc1, &config, adc_1_channel_7).expect("init adccontdriver");
    adc.start().expect("Start ADC continuous driver");
    let mut samples = [AdcMeasurement::default(); 512];

    let steps = VIS_BAND_CENTERS_HZ.len();
    let mut goertzel_vec: Vec<GoertzelIIR> = Vec::with_capacity(steps);

    for (idx, step) in VIS_BAND_CENTERS_HZ.iter().enumerate() {
        let g = GoertzelIIR::new(SAMPLE_RATE, *step, VIS_BAND_R_VALUES_44100[idx]);
        goertzel_vec.push(g);
    }

    // This is about as short as we can make the sleep loop without
    // getting hitting the watchdog timeout.
    const SLEEP_DURATION: Duration = Duration::from_millis(10);

    let mut normalized_magnitudes: Vec<f32> = Vec::with_capacity(steps);
    for _ in 0..steps {
        normalized_magnitudes.push(0.0);
    }

    display.clear(Rgb565::BLACK).expect("Display to clear");

    let mut last_time: Option<std::time::Instant> = None;
    let mut samples_acc: usize = 0;

    loop {
        'read_loop: while let Ok(num_read) = adc.read(&mut samples, 10) {
            if last_time.is_none() {
                last_time = Some(std::time::Instant::now());
            }

            // Increment by number of samples read in this chunk
            samples_acc += num_read;

            let now = std::time::Instant::now();
            let elapsed = now.duration_since(last_time.unwrap()).as_secs_f32();

            // Print every 1 second
            if elapsed >= 1.0 {
                let real_rate = samples_acc as f32 / elapsed;
                info!(">>> REAL HARDWARE RATE: {:.1} Hz <<<", real_rate);

                last_time = Some(now);
                samples_acc = 0;
            }

            let valid_data = &samples[0..num_read];

            for sample in valid_data.iter() {
                let raw_val = sample.data() as f32;
                let sample_i16 = raw_val.clamp(i16::MIN as f32, i16::MAX as f32) as i16;

                for g in goertzel_vec.iter_mut() {
                    g.update(sample_i16);
                }
            }
            // If num_read is below 512 we've exhausted the available samples.
            // Move on to visualizing and letting the watchdog task reset.
            if num_read < 512 {
                break 'read_loop;
            }
        }

        // Calculate Magnitudes (ONCE per frame)
        // Only ask for the result when we are ready to draw.
        for (i, g) in goertzel_vec.iter().enumerate() {
            normalized_magnitudes[i] = g.magnitude_normalized() * VISUALIZATION_GAIN;
        }

        // Visualization
        draw_equalizer(&mut display, &normalized_magnitudes).expect("Display to draw");

        // Put this thread to sleep so the watchdog doesn't reset us.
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
pub fn draw_equalizer<D>(display: &mut D, magnitudes: &[f32]) -> Result<(), D::Error>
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
            Rectangle::new(Point::new(x_pos, 0), Size::new(BAR_WIDTH, bar_top_y as u32))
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
    a1: f32,    // 2*r*cos(w0)
    a2: f32,    // -r^2,
    coeff: f32, // = 2*cos(w0)  (for power/mag formula)
    r: f32,     // keep r if you want normalization
}

impl GoertzelIIR {
    pub fn new(fs_hz: u32, target_hz: f32, r: f32) -> Self {
        let fs = fs_hz as f32;
        let w0 = 2.0 * PI * target_hz / fs;
        let c = w0.cos();
        let coeff = 2.0 * c;
        let a1 = 2.0 * r * c;
        let a2 = -r * r;
        Self {
            s1: 0.0,
            s2: 0.0,
            a1,
            a2,
            coeff,
            r,
        }
    }
    /// Feed one i16, get instantaneous magnitude (leaky window).
    pub fn update(&mut self, xi: i16) {
        // NB: If you're working with 16-bit ADCs, you'll need to scale the input:
        // let x = (xi as f32) / 32768.0;
        // Or, if you're using 12-bit ADCs:
        let x = (xi as f32 - 2048.0) / 2048.0;
        let s0 = x + self.a1 * self.s1 + self.a2 * self.s2;
        self.s2 = self.s1;
        self.s1 = s0;
    }
    pub fn reset(&mut self) {
        self.s1 = 0.0;
        self.s2 = 0.0;
    }

    pub fn magnitude_normalized(&self) -> f32 {
        // crude but useful: compensate build-up ~ 1/(1-r)
        let mag = (self.s1 * self.s1 + self.s2 * self.s2 - self.coeff * self.s1 * self.s2)
            .max(0.0)
            .sqrt();
        (1.0 - self.r) * mag
    }
}
