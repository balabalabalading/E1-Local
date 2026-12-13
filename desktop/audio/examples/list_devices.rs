//! Read-only output endpoint inspection; never opens a stream or captures audio.
use e1_audio::enumerate_output_devices;
use std::process::ExitCode;

fn main() -> ExitCode {
    let devices = match enumerate_output_devices() {
        Ok(devices) => devices,
        Err(error) => {
            eprintln!("Output device query failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    for device in devices {
        println!("id: {:?}\nname: {:?}", device.id, device.name);
        match device.format {
            Some(format) => println!(
                "format: {} Hz, {} channel(s), {}",
                format.sample_rate, format.channels, format.sample_format
            ),
            None => println!("format: unsupported or unavailable"),
        }
    }
    ExitCode::SUCCESS
}
