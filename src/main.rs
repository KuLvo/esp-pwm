#![no_std]
#![no_main]

mod ota;

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use embassy_executor::Spawner;
use embassy_futures::select::select;
use embassy_net::{tcp::TcpSocket, Config as NetConfig, Ipv4Address, Ipv4Cidr, Runner, StackResources, StaticConfigV4};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::mutex::Mutex;
use embassy_time::{Duration, Timer};
use embedded_io_async::Write;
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
    rng::Rng,
    time::Rate,
    timer::timg::TimerGroup,
};
use esp_println::println;
use esp_radio::ble::controller::BleConnector;
use esp_radio::wifi::{
    AccessPointConfig, ClientConfig, ModeConfig, WifiController,
};
use esp_storage::FlashStorage;
use static_cell::StaticCell;
use trouble_host::prelude::*;

esp_bootloader_esp_idf::esp_app_desc!();

const CONNECTIONS_MAX: usize = 1;
const L2CAP_CHANNELS_MAX: usize = 2;

static OTA_ENABLED: AtomicBool = AtomicBool::new(false);
static WIFI_MODE: AtomicU8 = AtomicU8::new(0); // 0 = STA, 1 = AP
static WIFI_CONNECTED: AtomicBool = AtomicBool::new(false);
static IPV4_BE: AtomicU32 = AtomicU32::new(0);

struct WifiCreds {
    ssid: [u8; 32],
    ssid_len: usize,
    pass: [u8; 64],
    pass_len: usize,
}

static WIFI_CREDS: Mutex<CriticalSectionRawMutex, WifiCreds> = Mutex::new(WifiCreds {
    ssid: [0u8; 32],
    ssid_len: 0,
    pass: [0u8; 64],
    pass_len: 0,
});
static FLASH_STORE: Mutex<CriticalSectionRawMutex, Option<FlashStorage<'static>>> = Mutex::new(None);

#[gatt_server]
struct Server {
    fan_service: FanService,
}

#[gatt_service(uuid = "12345678-1234-5678-1234-56789abcdef0")]
struct FanService {
    #[characteristic(uuid = "12345678-1234-5678-1234-56789abcdef1", read, write, value = 0)]
    duty: u8,
    #[characteristic(uuid = "12345678-1234-5678-1234-56789abcdef2", read, write, value = 0)]
    ota_enable: u8,
    #[characteristic(uuid = "12345678-1234-5678-1234-56789abcdef3", read, write, value = 0)]
    wifi_mode: u8,
    #[characteristic(uuid = "12345678-1234-5678-1234-56789abcdef4", write, value = [0; 32])]
    wifi_ssid: [u8; 32],
    #[characteristic(uuid = "12345678-1234-5678-1234-56789abcdef5", write, value = [0; 64])]
    wifi_pass: [u8; 64],
    #[characteristic(uuid = "12345678-1234-5678-1234-56789abcdef6", write, value = 0)]
    wifi_save: u8,
    #[characteristic(uuid = "12345678-1234-5678-1234-56789abcdef7", read, value = [0; 7])]
    ota_status: [u8; 7],
}

#[embassy_executor::task(pool_size = 2)]
async fn net_task(mut runner: Runner<'static, esp_radio::wifi::WifiDevice<'static>>) {
    runner.run().await
}

#[embassy_executor::task]
async fn wifi_ota_task(
    mut controller: WifiController<'static>,
    sta_stack: embassy_net::Stack<'static>,
    ap_stack: embassy_net::Stack<'static>,
) {
    loop {
        if !OTA_ENABLED.load(Ordering::Relaxed) {
            WIFI_CONNECTED.store(false, Ordering::Relaxed);
            IPV4_BE.store(0, Ordering::Relaxed);
            let _ = controller.stop_async().await;
            Timer::after(Duration::from_millis(200)).await;
            continue;
        }

        let mode = WIFI_MODE.load(Ordering::Relaxed);
        if mode == 1 {
            // AP mode
            let ap_cfg = AccessPointConfig::default()
                .with_ssid("ESP32C3-Fan-OTA".into());
            let _ = controller.set_config(&ModeConfig::AccessPoint(ap_cfg));
            let _ = controller.start_async().await;
            WIFI_CONNECTED.store(true, Ordering::Relaxed);
            IPV4_BE.store(u32::from_be_bytes([192, 168, 4, 1]), Ordering::Relaxed);
            println!("OTA AP started: ESP32C3-Fan-OTA (192.168.4.1:9000)");
        } else {
            // STA mode
            let (ssid_str, pass_str) = {
                let creds = WIFI_CREDS.lock().await;
                let s = core::str::from_utf8(&creds.ssid[..creds.ssid_len]).unwrap_or("");
                let p = core::str::from_utf8(&creds.pass[..creds.pass_len]).unwrap_or("");
                (
                    heapless::String::<32>::try_from(s).unwrap_or_default(),
                    heapless::String::<64>::try_from(p).unwrap_or_default(),
                )
            };
            let sta_cfg = ClientConfig::default()
                .with_ssid(ssid_str.as_str().into())
                .with_password(pass_str.as_str().into());
            let _ = controller.set_config(&ModeConfig::Client(sta_cfg));
            let _ = controller.start_async().await;
            if controller.connect_async().await.is_ok() {
                sta_stack.wait_config_up().await;
                if let Some(cfg) = sta_stack.config_v4() {
                    let octets = cfg.address.address().octets();
                    IPV4_BE.store(u32::from_be_bytes(octets), Ordering::Relaxed);
                    WIFI_CONNECTED.store(true, Ordering::Relaxed);
                    println!("OTA STA connected: {}.{}.{}.{}:9000", octets[0], octets[1], octets[2], octets[3]);
                }
            } else {
                println!("OTA STA connect failed, retrying...");
                Timer::after(Duration::from_secs(2)).await;
                continue;
            }
        }

        // TCP :9000 OTA loop
        let active_stack = if mode == 1 { ap_stack } else { sta_stack };
        let mut rx_buf = [0u8; 1024];
        let mut tx_buf = [0u8; 1024];
        let mut socket = TcpSocket::new(active_stack, &mut rx_buf, &mut tx_buf);
        socket.set_timeout(Some(Duration::from_secs(30)));

        while OTA_ENABLED.load(Ordering::Relaxed) {
            if socket.accept(9000).await.is_err() {
                Timer::after(Duration::from_millis(100)).await;
                continue;
            }
            println!("OTA TCP client connected");
            let mut session = ota::OtaSession::new();
            let mut frame_buf = [0u8; 600];
            let mut frame_len = 0usize;
            let mut read_buf = [0u8; 256];
            let mut out_buf = [0u8; 256];

            while OTA_ENABLED.load(Ordering::Relaxed) {
                match socket.read(&mut read_buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        for &b in &read_buf[..n] {
                            if b == 0 {
                                if frame_len > 0 {
                                    let res = {
                                        let mut guard = FLASH_STORE.lock().await;
                                        if let Some(flash) = guard.as_mut() {
                                            session.handle_cobs_frame(
                                                &frame_buf[..frame_len],
                                                flash,
                                                &mut out_buf,
                                            )
                                        } else {
                                            None
                                        }
                                    };
                                    if let Some((resp_n, reboot)) = res {
                                        let _ = socket.write_all(&out_buf[..resp_n]).await;
                                        let _ = socket.flush().await;
                                        if reboot {
                                            println!("OTA applied, rebooting...");
                                            Timer::after(Duration::from_millis(200)).await;
                                            esp_hal::system::software_reset();
                                        }
                                    }
                                    frame_len = 0;
                                }
                            } else if frame_len < frame_buf.len() {
                                frame_buf[frame_len] = b;
                                frame_len += 1;
                            } else {
                                frame_len = 0;
                            }
                        }
                    }
                }
            }
            socket.close();
        }
    }
}

#[esp_rtos::main]
async fn main(spawner: Spawner) {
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

    esp_alloc::heap_allocator!(size: 110 * 1024);

    // Initialize FlashStorage, confirm running OTA image (prevent rollback), and load saved Wi-Fi credentials
    {
        let mut flash = FlashStorage::new(peripherals.FLASH);
        ota::confirm_running_image(&mut flash);
        if let Some((ssid, slen, pass, plen)) = ota::load_wifi_cfg(&mut flash) {
            let mut creds = WIFI_CREDS.lock().await;
            creds.ssid = ssid;
            creds.ssid_len = slen;
            creds.pass = pass;
            creds.pass_len = plen;
            println!("Loaded saved Wi-Fi SSID from Flash");
        }
        *FLASH_STORE.lock().await = Some(flash);
    }

    let timg0 = TimerGroup::new(peripherals.TIMG0);
    let sw_int = esp_hal::interrupt::software::SoftwareInterruptControl::new(peripherals.SW_INTERRUPT);
    esp_rtos::start(timg0.timer0, sw_int.software_interrupt0);

    static RADIO: StaticCell<esp_radio::Controller<'static>> = StaticCell::new();
    let radio_init = RADIO.init(esp_radio::init().unwrap());

    // Wi-Fi + embassy-net setup
    let (wifi_controller, interfaces) =
        esp_radio::wifi::new(radio_init, peripherals.WIFI, Default::default()).unwrap();
    static STA_NET_RESOURCES: StaticCell<StackResources<3>> = StaticCell::new();
    static AP_NET_RESOURCES: StaticCell<StackResources<3>> = StaticCell::new();
    let rng = Rng::new();
    let seed = (rng.random() as u64) << 32 | (rng.random() as u64);
    let (sta_stack, sta_runner) = embassy_net::new(
        interfaces.sta,
        NetConfig::dhcpv4(Default::default()),
        STA_NET_RESOURCES.init(StackResources::new()),
        seed,
    );
    let ap_net_cfg = NetConfig::ipv4_static(StaticConfigV4 {
        address: Ipv4Cidr::new(Ipv4Address::new(192, 168, 4, 1), 24),
        gateway: Some(Ipv4Address::new(192, 168, 4, 1)),
        dns_servers: Default::default(),
    });
    let (ap_stack, ap_runner) = embassy_net::new(
        interfaces.ap,
        ap_net_cfg,
        AP_NET_RESOURCES.init(StackResources::new()),
        seed ^ 0x1234_5678,
    );
    spawner.spawn(net_task(sta_runner)).unwrap();
    spawner.spawn(net_task(ap_runner)).unwrap();
    spawner.spawn(wifi_ota_task(wifi_controller, sta_stack, ap_stack)).unwrap();

    // BLE setup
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
                // Keep ota_status characteristic updated
                let ip = IPV4_BE.load(Ordering::Relaxed).to_be_bytes();
                let status = [
                    OTA_ENABLED.load(Ordering::Relaxed) as u8,
                    WIFI_MODE.load(Ordering::Relaxed),
                    WIFI_CONNECTED.load(Ordering::Relaxed) as u8,
                    ip[0],
                    ip[1],
                    ip[2],
                    ip[3],
                ];
                let _ = server.set(&server.fan_service.ota_status, &status);

                match conn.next().await {
                    GattConnectionEvent::Disconnected { reason } => {
                        println!("BLE disconnected: {:?}", reason);
                        break;
                    }
                    GattConnectionEvent::Gatt { event } => {
                        if let GattEvent::Write(write_event) = &event {
                            let h = write_event.handle();
                            let data = write_event.data();
                            if h == server.fan_service.duty.handle {
                                if let Some(&val) = data.first() {
                                    let duty = val.min(100);
                                    let _ = channel0.set_duty(duty);
                                    let _ = server.set(&server.fan_service.duty, &duty);
                                    println!("Fan duty updated to {}%", duty);
                                }
                            } else if h == server.fan_service.ota_enable.handle {
                                if let Some(&val) = data.first() {
                                    let en = val != 0;
                                    OTA_ENABLED.store(en, Ordering::Relaxed);
                                    let _ = server.set(&server.fan_service.ota_enable, &(en as u8));
                                    println!("OTA enable: {}", en);
                                }
                            } else if h == server.fan_service.wifi_mode.handle {
                                if let Some(&val) = data.first() {
                                    let mode = if val != 0 { 1 } else { 0 };
                                    WIFI_MODE.store(mode, Ordering::Relaxed);
                                    let _ = server.set(&server.fan_service.wifi_mode, &mode);
                                    println!("Wi-Fi mode: {}", if mode == 1 { "AP" } else { "STA" });
                                }
                            } else if h == server.fan_service.wifi_ssid.handle {
                                let len = data.iter().position(|&b| b == 0).unwrap_or(data.len()).min(32);
                                let mut creds = WIFI_CREDS.lock().await;
                                creds.ssid[..len].copy_from_slice(&data[..len]);
                                creds.ssid_len = len;
                                println!("Wi-Fi SSID updated ({} bytes)", len);
                            } else if h == server.fan_service.wifi_pass.handle {
                                let len = data.iter().position(|&b| b == 0).unwrap_or(data.len()).min(64);
                                let mut creds = WIFI_CREDS.lock().await;
                                creds.pass[..len].copy_from_slice(&data[..len]);
                                creds.pass_len = len;
                                println!("Wi-Fi PASS updated ({} bytes)", len);
                            } else if h == server.fan_service.wifi_save.handle {
                                if let Some(&val) = data.first() {
                                    if val != 0 {
                                        let creds = WIFI_CREDS.lock().await;
                                        let mut guard = FLASH_STORE.lock().await;
                                        if let Some(flash) = guard.as_mut() {
                                            ota::save_wifi_cfg(
                                                flash,
                                                &creds.ssid[..creds.ssid_len],
                                                &creds.pass[..creds.pass_len],
                                            );
                                            println!("Wi-Fi credentials saved to Flash");
                                        }
                                    }
                                }
                            }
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
