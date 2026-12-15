#![no_std]
#![no_main]

use embassy_executor::Spawner;
use embassy_futures::select::select;
use esp_alloc as _;
use esp_backtrace as _;
use esp_hal::{
    clock::CpuClock,
    gpio::DriveMode,
    ledc::{
        channel::{self, ChannelIFace},
        timer::{self, TimerIFace},
        LSGlobalClkSource, Ledc, LowSpeed,
    },
    time::Rate,
    timer::timg::TimerGroup,
};
use esp_println::println;
use esp_radio::ble::controller::BleConnector;
use static_cell::StaticCell;
use trouble_host::prelude::*;

esp_bootloader_esp_idf::esp_app_desc!();

const CONNECTIONS_MAX: usize = 1;
const L2CAP_CHANNELS_MAX: usize = 2;

#[gatt_server]
struct Server {
    fan_service: FanService,
}

#[gatt_service(uuid = "12345678-1234-5678-1234-56789abcdef0")]
struct FanService {
    #[characteristic(
        uuid = "12345678-1234-5678-1234-56789abcdef1",
        read,
        write,
        value = 0
    )]
    duty: u8,
}

#[esp_rtos::main]
async fn main(_spawner: Spawner) {
    esp_println::logger::init_logger_from_env();

    let config = esp_hal::Config::default().with_cpu_clock(CpuClock::max());
    let peripherals = esp_hal::init(config);

    // Initialize LEDC PWM on GPIO0 immediately with 0% duty (low level)
    let mut ledc = Ledc::new(peripherals.LEDC);
    ledc.set_global_slow_clock(LSGlobalClkSource::APBClk);

    let mut lstimer0 = ledc.timer::<LowSpeed>(timer::Number::Timer0);
    lstimer0
        .configure(timer::config::Config {
            duty: timer::config::Duty::Duty8Bit,
            clock_source: timer::LSClockSource::APBClk,
            frequency: Rate::from_khz(25),
        })
        .unwrap();

    let mut channel0 = ledc.channel(channel::Number::Channel0, peripherals.GPIO0);
    channel0
        .configure(channel::config::Config {
            timer: &lstimer0,
            duty_pct: 0,
            drive_mode: DriveMode::PushPull,
        })
        .unwrap();
    let _ = channel0.set_duty(0);
    println!("Fan PWM initialized on GPIO0 at 25kHz, duty=0% (quiet)");

    esp_alloc::heap_allocator!(size: 72 * 1024);

    let timg0 = TimerGroup::new(peripherals.TIMG0);
    let sw_int = esp_hal::interrupt::software::SoftwareInterruptControl::new(peripherals.SW_INTERRUPT);
    esp_rtos::start(timg0.timer0, sw_int.software_interrupt0);

    static RADIO: StaticCell<esp_radio::Controller<'static>> = StaticCell::new();
    let radio_init = RADIO.init(esp_radio::init().unwrap());
    let connector = BleConnector::new(radio_init, peripherals.BT, Default::default()).unwrap();
    let controller: ExternalController<_, 20> = ExternalController::new(connector);

    let address = Address::random([0xff, 0x8f, 0x1a, 0x05, 0xe4, 0xff]);
    let mut resources: HostResources<DefaultPacketPool, CONNECTIONS_MAX, L2CAP_CHANNELS_MAX> =
        HostResources::new();
    let stack = trouble_host::new(controller, &mut resources).set_random_address(address);
    let trouble_host::Host {
        mut peripheral,
        runner,
        ..
    } = stack.build();

    let server = Server::new_with_config(GapConfig::Peripheral(PeripheralConfig {
        name: "ESP32C3-Fan",
        appearance: &appearance::power_device::GENERIC_POWER_DEVICE,
    }))
    .unwrap();

    let ble_task = async {
        loop {
            let mut adv_data = [0u8; 31];
            let len = AdStructure::encode_slice(
                &[
                    AdStructure::Flags(LE_GENERAL_DISCOVERABLE | BR_EDR_NOT_SUPPORTED),
                    AdStructure::CompleteLocalName(b"ESP32C3-Fan"),
                ],
                &mut adv_data,
            )
            .unwrap();

            println!("BLE advertising as 'ESP32C3-Fan'...");
            let advertiser = peripheral
                .advertise(
                    &Default::default(),
                    Advertisement::ConnectableScannableUndirected {
                        adv_data: &adv_data[..len],
                        scan_data: &[],
                    },
                )
                .await
                .unwrap();

            let conn = advertiser.accept().await.unwrap().with_attribute_server(&server).unwrap();
            println!("BLE client connected");

            loop {
                match conn.next().await {
                    GattConnectionEvent::Disconnected { reason } => {
                        println!("BLE disconnected: {:?}", reason);
                        break;
                    }
                    GattConnectionEvent::Gatt { event } => {
                        match &event {
                            GattEvent::Write(write_event) => {
                                if write_event.handle() == server.fan_service.duty.handle {
                                    if let Some(&val) = write_event.data().first() {
                                        let duty = val.min(100);
                                        let _ = channel0.set_duty(duty);
                                        let _ = server.set(&server.fan_service.duty, &duty);
                                        println!("Fan duty updated to {}%", duty);
                                    }
                                }
                            }
                            _ => {}
                        }
                        match event.accept() {
                            Ok(reply) => reply.send().await,
                            Err(e) => println!("Gatt reply error: {:?}", e),
                        }
                    }
                    _ => {}
                }
            }
        }
    };

    let runner_task = async {
        let mut runner = runner;
        let _ = runner.run().await;
    };

    select(runner_task, ble_task).await;
}
