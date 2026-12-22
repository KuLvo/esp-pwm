use std::path::PathBuf;
use std::time::Duration;

use btleplug::api::{Central, Manager as _, Peripheral as _, ScanFilter, WriteType};
use btleplug::platform::{Manager, Peripheral};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use uuid::Uuid;

pub const DEVICE_NAME: &str = "ESP32C3-Fan";

const UUID_DUTY: Uuid = Uuid::from_u128(0x12345678_1234_5678_1234_56789abcdef1);
const UUID_OTA_EN: Uuid = Uuid::from_u128(0x12345678_1234_5678_1234_56789abcdef2);
const UUID_WIFI_MODE: Uuid = Uuid::from_u128(0x12345678_1234_5678_1234_56789abcdef3);
const UUID_WIFI_SSID: Uuid = Uuid::from_u128(0x12345678_1234_5678_1234_56789abcdef4);
const UUID_WIFI_PASS: Uuid = Uuid::from_u128(0x12345678_1234_5678_1234_56789abcdef5);
const UUID_WIFI_SAVE: Uuid = Uuid::from_u128(0x12345678_1234_5678_1234_56789abcdef6);
const UUID_OTA_STATUS: Uuid = Uuid::from_u128(0x12345678_1234_5678_1234_56789abcdef7);

#[derive(Debug, Clone)]
pub enum BackendCmd {
    Connect,
    Disconnect,
    SetDuty(u8),
    SetOtaEnable(bool),
    SetWifiMode(u8), // 0 = STA, 1 = AP
    SetWifiCreds {
        ssid: String,
        pass: String,
        save_nvs: bool,
    },
    PollStatus,
    PushOta {
        ip: String,
        bin_path: PathBuf,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnState {
    Disconnected,
    Scanning,
    Connected,
}

#[derive(Debug, Clone)]
pub enum BackendEvent {
    ConnState(ConnState, String),
    Duty(u8),
    OtaStatus {
        enabled: bool,
        mode_ap: bool,
        wifi_connected: bool,
        ip: [u8; 4],
    },
    OtaProgress {
        fraction: f32,
        text: String,
    },
    OtaFinished {
        ok: bool,
        message: String,
    },
    Toast {
        is_error: bool,
        message: String,
    },
}

pub fn spawn_backend(
    ctx: egui::Context,
) -> (
    mpsc::UnboundedSender<BackendCmd>,
    mpsc::UnboundedReceiver<BackendEvent>,
) {
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<BackendCmd>();
    let (evt_tx, evt_rx) = mpsc::unbounded_channel::<BackendEvent>();

    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");

        rt.block_on(async move {
            let mut peripheral: Option<Peripheral> = None;

            let emit = |ev: BackendEvent| {
                let _ = evt_tx.send(ev);
                ctx.request_repaint();
            };

            while let Some(cmd) = cmd_rx.recv().await {
                match cmd {
                    BackendCmd::Connect => {
                        emit(BackendEvent::ConnState(
                            ConnState::Scanning,
                            "正在扫描 ESP32C3-Fan…".into(),
                        ));
                        match connect_fan().await {
                            Ok(p) => {
                                let duty = read_char(&p, UUID_DUTY)
                                    .await
                                    .ok()
                                    .and_then(|v| v.first().copied())
                                    .unwrap_or(0);
                                emit(BackendEvent::Duty(duty));

                                if let Ok(st) = read_char(&p, UUID_OTA_STATUS).await {
                                    if st.len() >= 7 {
                                        emit(BackendEvent::OtaStatus {
                                            enabled: st[0] != 0,
                                            mode_ap: st[1] != 0,
                                            wifi_connected: st[2] != 0,
                                            ip: [st[3], st[4], st[5], st[6]],
                                        });
                                    }
                                }

                                peripheral = Some(p);
                                emit(BackendEvent::ConnState(
                                    ConnState::Connected,
                                    "已连接 ESP32C3-Fan".into(),
                                ));
                            }
                            Err(e) => {
                                peripheral = None;
                                emit(BackendEvent::ConnState(
                                    ConnState::Disconnected,
                                    format!("连接失败：{e}"),
                                ));
                                emit(BackendEvent::Toast {
                                    is_error: true,
                                    message: format!("未找到设备或连接失败：{e}"),
                                });
                            }
                        }
                    }
                    BackendCmd::Disconnect => {
                        if let Some(p) = peripheral.take() {
                            let _ = p.disconnect().await;
                        }
                        emit(BackendEvent::ConnState(
                            ConnState::Disconnected,
                            "已断开连接".into(),
                        ));
                    }
                    BackendCmd::SetDuty(duty) => {
                        if let Some(p) = &peripheral {
                            if let Err(e) = write_char(p, UUID_DUTY, &[duty.min(100)]).await {
                                emit(BackendEvent::Toast {
                                    is_error: true,
                                    message: format!("设置转速失败：{e}"),
                                });
                            }
                        }
                    }
                    BackendCmd::SetOtaEnable(en) => {
                        if let Some(p) = &peripheral {
                            match write_char(p, UUID_OTA_EN, &[en as u8]).await {
                                Ok(_) => {
                                    emit(BackendEvent::Toast {
                                        is_error: false,
                                        message: if en {
                                            "OTA 服务已开启，正在等待网络就绪…".into()
                                        } else {
                                            "OTA 服务已关闭".into()
                                        },
                                    });
                                }
                                Err(e) => emit(BackendEvent::Toast {
                                    is_error: true,
                                    message: format!("切换 OTA 开关失败：{e}"),
                                }),
                            }
                        }
                    }
                    BackendCmd::SetWifiMode(mode) => {
                        if let Some(p) = &peripheral {
                            if let Err(e) = write_char(p, UUID_WIFI_MODE, &[mode]).await {
                                emit(BackendEvent::Toast {
                                    is_error: true,
                                    message: format!("切换模式失败：{e}"),
                                });
                            }
                        }
                    }
                    BackendCmd::SetWifiCreds {
                        ssid,
                        pass,
                        save_nvs,
                    } => {
                        if let Some(p) = &peripheral {
                            let mut sbuf = [0u8; 32];
                            let sb = ssid.as_bytes();
                            let slen = sb.len().min(32);
                            sbuf[..slen].copy_from_slice(&sb[..slen]);

                            let mut pbuf = [0u8; 64];
                            let pb = pass.as_bytes();
                            let plen = pb.len().min(64);
                            pbuf[..plen].copy_from_slice(&pb[..plen]);

                            let res = async {
                                write_char(p, UUID_WIFI_SSID, &sbuf).await?;
                                write_char(p, UUID_WIFI_PASS, &pbuf).await?;
                                write_char(p, UUID_WIFI_SAVE, &[save_nvs as u8]).await?;
                                Ok::<(), String>(())
                            }
                            .await;

                            match res {
                                Ok(_) => emit(BackendEvent::Toast {
                                    is_error: false,
                                    message: if save_nvs {
                                        "Wi-Fi 配网已发送并保存到 Flash".into()
                                    } else {
                                        "Wi-Fi 配网已发送（仅内存生效）".into()
                                    },
                                }),
                                Err(e) => emit(BackendEvent::Toast {
                                    is_error: true,
                                    message: format!("配网失败：{e}"),
                                }),
                            }
                        }
                    }
                    BackendCmd::PollStatus => {
                        if let Some(p) = &peripheral {
                            match read_char(p, UUID_OTA_STATUS).await {
                                Ok(st) if st.len() >= 7 => {
                                    emit(BackendEvent::OtaStatus {
                                        enabled: st[0] != 0,
                                        mode_ap: st[1] != 0,
                                        wifi_connected: st[2] != 0,
                                        ip: [st[3], st[4], st[5], st[6]],
                                    });
                                }
                                Err(_) => {
                                    // Connection might have dropped (e.g. after OTA reboot)
                                    peripheral = None;
                                    emit(BackendEvent::ConnState(
                                        ConnState::Disconnected,
                                        "设备已断开连接".into(),
                                    ));
                                }
                                _ => {}
                            }
                        }
                    }
                    BackendCmd::PushOta { ip, bin_path } => {
                        let evt_tx2 = evt_tx.clone();
                        let ctx2 = ctx.clone();
                        tokio::spawn(async move {
                            let emit2 = |ev: BackendEvent| {
                                let _ = evt_tx2.send(ev);
                                ctx2.request_repaint();
                            };
                            match push_ota_tcp(&ip, &bin_path, &emit2).await {
                                Ok(()) => emit2(BackendEvent::OtaFinished {
                                    ok: true,
                                    message: "OTA 更新成功，设备正在重启切槽！".into(),
                                }),
                                Err(e) => emit2(BackendEvent::OtaFinished {
                                    ok: false,
                                    message: format!("OTA 更新失败：{e}"),
                                }),
                            }
                        });
                    }
                }
            }
        });
    });

    (cmd_tx, evt_rx)
}

async fn connect_fan() -> Result<Peripheral, String> {
    let manager = Manager::new().await.map_err(|e| e.to_string())?;
    let adapters = manager.adapters().await.map_err(|e| e.to_string())?;
    let central = adapters
        .into_iter()
        .next()
        .ok_or_else(|| "未检测到本机蓝牙适配器".to_string())?;

    central
        .start_scan(ScanFilter::default())
        .await
        .map_err(|e| e.to_string())?;

    let mut found = None;
    for _ in 0..16 {
        tokio::time::sleep(Duration::from_millis(400)).await;
        let peripherals = central.peripherals().await.map_err(|e| e.to_string())?;
        for p in peripherals {
            if let Ok(Some(props)) = p.properties().await {
                if props.local_name.as_deref() == Some(DEVICE_NAME) {
                    found = Some(p);
                    break;
                }
            }
        }
        if found.is_some() {
            break;
        }
    }
    let _ = central.stop_scan().await;

    let p = found.ok_or_else(|| format!("未扫描到 {DEVICE_NAME}"))?;
    p.connect().await.map_err(|e| e.to_string())?;
    p.discover_services().await.map_err(|e| e.to_string())?;
    Ok(p)
}

async fn read_char(p: &Peripheral, uuid: Uuid) -> Result<Vec<u8>, String> {
    let ch = p
        .characteristics()
        .into_iter()
        .find(|c| c.uuid == uuid)
        .ok_or_else(|| format!("缺少特征值 {uuid}"))?;
    p.read(&ch).await.map_err(|e| e.to_string())
}

async fn write_char(p: &Peripheral, uuid: Uuid, data: &[u8]) -> Result<(), String> {
    let ch = p
        .characteristics()
        .into_iter()
        .find(|c| c.uuid == uuid)
        .ok_or_else(|| format!("缺少特征值 {uuid}"))?;
    p.write(&ch, data, WriteType::WithResponse)
        .await
        .map_err(|e| e.to_string())
}

fn cobs_encode(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + data.len() / 254 + 3);
    out.push(0);
    let mut code_idx = 0usize;
    let mut code = 1u8;
    for &b in data {
        if b == 0 {
            out[code_idx] = code;
            code_idx = out.len();
            out.push(0);
            code = 1;
        } else {
            out.push(b);
            code += 1;
            if code == 0xFF {
                out[code_idx] = code;
                code_idx = out.len();
                out.push(0);
                code = 1;
            }
        }
    }
    out[code_idx] = code;
    out.push(0);
    out
}

fn cobs_decode(data: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        let code = data[i] as usize;
        if code == 0 {
            return Err("COBS decode error".into());
        }
        i += 1;
        for _ in 1..code {
            if i >= data.len() {
                return Err("COBS truncated".into());
            }
            out.push(data[i]);
            i += 1;
        }
        if code < 0xFF && i < data.len() {
            out.push(0);
        }
    }
    Ok(out)
}

async fn send_recv(stream: &mut TcpStream, payload: &[u8]) -> Result<Vec<u8>, String> {
    let encoded = cobs_encode(payload);
    stream
        .write_all(&encoded)
        .await
        .map_err(|e| format!("发送失败: {e}"))?;

    let mut buf = Vec::with_capacity(32);
    let mut b = [0u8; 1];
    loop {
        let n = tokio::time::timeout(Duration::from_secs(15), stream.read(&mut b))
            .await
            .map_err(|_| "设备响应超时".to_string())?
            .map_err(|e| format!("读取失败: {e}"))?;
        if n == 0 {
            return Err("TCP 连接被设备关闭".into());
        }
        if b[0] == 0 {
            return cobs_decode(&buf);
        }
        buf.push(b[0]);
    }
}

async fn push_ota_tcp<F: Fn(BackendEvent)>(
    ip: &str,
    bin_path: &PathBuf,
    emit: &F,
) -> Result<(), String> {
    let fw = std::fs::read(bin_path).map_err(|e| format!("无法读取固件文件: {e}"))?;
    let total = fw.len() as u32;
    if total == 0 {
        return Err("固件文件为空".into());
    }

    emit(BackendEvent::OtaProgress {
        fraction: 0.0,
        text: format!("正在连接 {ip}:9000…"),
    });

    let mut stream = tokio::time::timeout(
        Duration::from_secs(10),
        TcpStream::connect(format!("{ip}:9000")),
    )
    .await
    .map_err(|_| format!("连接 {ip}:9000 超时"))?
    .map_err(|e| format!("连接 {ip}:9000 失败: {e}"))?;

    let mut begin = Vec::with_capacity(5);
    begin.push(0x01);
    begin.extend_from_slice(&total.to_le_bytes());
    let r = send_recv(&mut stream, &begin).await?;
    if r.len() < 2 || r[1] != 1 {
        return Err("设备拒绝了 OTA Begin（镜像过大或状态异常）".into());
    }

    let chunk_size = 256usize;
    let mut offset = 0usize;
    while offset < fw.len() {
        let end = (offset + chunk_size).min(fw.len());
        let mut pkt = Vec::with_capacity(5 + (end - offset));
        pkt.push(0x02);
        pkt.extend_from_slice(&(offset as u32).to_le_bytes());
        pkt.extend_from_slice(&fw[offset..end]);
        let r = send_recv(&mut stream, &pkt).await?;
        if r.len() < 2 || r[1] != 1 {
            return Err(format!("写入分片失败 (offset={offset})"));
        }
        offset = end;
        if offset % (chunk_size * 16) == 0 || offset == fw.len() {
            let frac = offset as f32 / total as f32;
            emit(BackendEvent::OtaProgress {
                fraction: frac,
                text: format!(
                    "正在写入 {:.1} KB / {:.1} KB ({:.0}%)",
                    offset as f32 / 1024.0,
                    total as f32 / 1024.0,
                    frac * 100.0
                ),
            });
        }
    }

    let r = send_recv(&mut stream, &[0x03]).await?;
    if r.len() < 2 || r[1] != 1 {
        return Err("固件完整性校验失败 (End 拒绝)".into());
    }

    let r = send_recv(&mut stream, &[0x04]).await?;
    if r.len() < 2 || r[1] != 1 {
        return Err("切换启动槽失败 (Apply 拒绝)".into());
    }

    Ok(())
}
