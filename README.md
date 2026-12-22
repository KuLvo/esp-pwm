# ESP32-C3 BLE 无线风扇调速器（支持 Wi-Fi STA/AP OTA 与自动回退）

基于 **Rust `no_std` + `esp-rs`**（`esp-hal 1.0` + `esp-rtos` + `esp-radio` + `trouble-host`）实现的 ESP32-C3 SuperMini 无线风扇 PWM 调速器，支持 BLE GATT 实时调速、BLE 按需配网/启停 Wi-Fi OTA（STA/AP 双模式）以及双槽 OTA 更新失败自动回退。

---

## 1. 功能特性

- **静音启动**：开机立即初始化 `GPIO0` 为 **25 kHz** LEDC PWM，默认占空比 `0%`（低电平，最低转速）。
- **BLE GATT 实时调速**：广播名称 `ESP32C3-Fan`，通过 GATT 特征值读写 `0`–`100` 占空比。
- **BLE 控制 Wi-Fi 配网与 OTA 开关**：
  - 支持通过 BLE 写入 Wi-Fi SSID / 密码，并由 BLE 指令决定**是否持久化到 Flash/NVS**（`0xE000`）。
  - 支持在 **STA 模式**（连入路由器）与 **AP 模式**（设备自建热点 `ESP32C3-Fan-OTA`，IP `192.168.4.1`）之间切换。
  - 平时仅开启 BLE，打开 OTA 开关后按需启动 Wi-Fi 与 TCP `:9000` 服务。
- **双槽 OTA 与自动回退**：
  - 使用 `ota_0` / `ota_1` 双槽分区表（每槽 1,966,080 字节）。
  - 新固件写入并 `Apply` 时标记为 `ESP_OTA_IMG_NEW`，重启后只有通过初始化并调用 `confirm_running_image` 才确认为 `VALID`，否则 bootloader 自动回退到上一可用槽位。

---

## 2. 系统架构与工作流程

### 2.1 整体架构

```mermaid
flowchart LR
    PC["Windows 控制端<br/>fan_control.py"]
    subgraph ESP32C3["ESP32-C3 SuperMini (no_std)"]
        BLE["BLE GATT Server<br/>ESP32C3-Fan"]
        PWM["LEDC PWM<br/>GPIO0 @ 25kHz"]
        WIFI["Wi-Fi STA / AP<br/>embassy-net TCP :9000"]
        OTA["OTA 状态机<br/>COBS + FlashStorage"]
        FLASH["4MB Flash<br/>nvs / otadata / ota_0 / ota_1"]
    end
    FAN["4-Pin PWM 风扇"]

    PC <-->|"BLE GATT"| BLE
    BLE -->|"占空比 0..100%"| PWM -->|"PWM 信号"| FAN
    BLE -->|"启停 / 模式 / 配网"| WIFI
    BLE -->|"可选保存凭据"| FLASH
    PC <-->|"TCP :9000 (COBS)"| WIFI --> OTA <-->|"读写双槽与 otadata"| FLASH
```

### 2.2 OTA 与自动回退状态流

```mermaid
stateDiagram-v2
    [*] --> Idle: 开机默认 GPIO0=0% PWM
    Idle --> Confirm: confirm_running_image()
    Confirm --> BLE_Ready: 标记当前槽位 VALID

    BLE_Ready --> WiFi_Starting: GATT 写入 ota_enable=1
    WiFi_Starting --> STA_Mode: wifi_mode=0 (DHCP)
    WiFi_Starting --> AP_Mode: wifi_mode=1 (192.168.4.1)

    STA_Mode --> TCP_OTA: 监听 :9000
    AP_Mode --> TCP_OTA: 监听 :9000

    TCP_OTA --> Writing: Begin -> Chunk* -> End
    Writing --> Apply_Reboot: End 校验通过 & Apply 写入 NEW
    Writing --> TCP_OTA: 校验失败，拒绝切槽

    Apply_Reboot --> Boot_New: 软件重启
    Boot_New --> BLE_Ready: 初始化成功并确认 VALID
    Boot_New --> Rollback: 启动失败/崩溃，Bootloader 自动回退旧槽
```

---

## 3. BLE GATT 接口定义

Service UUID：`12345678-1234-5678-1234-56789abcdef0`

| Characteristic UUID | 名称 | 权限 | 格式 / 说明 |
|---|---|---|---|
| `...def1` | `duty` | Read / Write | 1 字节 `0..=100`，风扇 PWM 占空比百分比 |
| `...def2` | `ota_enable` | Read / Write | 1 字节 `0` 关闭 / `1` 开启 Wi-Fi OTA 服务 |
| `...def3` | `wifi_mode` | Read / Write | 1 字节 `0` STA 模式 / `1` AP 模式 |
| `...def4` | `wifi_ssid` | Write | 最多 32 字节 UTF-8 Wi-Fi 名称 |
| `...def5` | `wifi_pass` | Write | 最多 64 字节 UTF-8 Wi-Fi 密码 |
| `...def6` | `wifi_save` | Write | 1 字节 `1` 保存当前凭据到 Flash，`0` 仅存 RAM |
| `...def7` | `ota_status` | Read | 7 字节 `[ota_en, mode, connected, ip0, ip1, ip2, ip3]` |

---

## 4. 使用方法

### 4.1 编译与烧录

```powershell
cd fan-ble
cargo build --release --ignore-rust-version
espflash flash --port COM5 --partition-table partitions-ota.csv target/riscv32imc-unknown-none-elf/release/fan-ble
```

生成用于 OTA 推送的 `.bin` 镜像：

```powershell
espflash save-image --chip esp32c3 target/riscv32imc-unknown-none-elf/release/fan-ble fan-ble.bin
```

### 4.2 纯 Rust 桌面上位机（`fan-gui`）

基于 `eframe/egui` + `btleplug` + `tokio` 实现的纯 Rust Apple 风格桌面客户端，支持蓝牙实时调速（物理弹簧滑块、4 档预设）、深浅色主题切换、BLE 配网（可选 NVS 持久化）、STA/AP 模式切换与 `.bin` 固件 TCP OTA 推送：

```powershell
cd fan-ble/fan-gui
cargo run --release
```

### 4.3 Windows 命令行控制脚本（`fan_control.py`）

依赖：`pip install bleak`

```powershell
python fan_control.py
```

进入交互命令行后支持以下指令：
- `0`–`100`：设置风扇转速百分比
- `wifi <ssid> <pass> [save]`：BLE 配网（带 `save` 则写入 Flash）
- `mode sta` / `mode ap`：切换 STA 或 AP 模式
- `ota on` / `ota off`：开启或关闭 Wi-Fi OTA 服务
- `status`：查看当前 OTA 状态、模式与 IPv4 地址
- `push <ip> <bin_path>`：通过 TCP `:9000` 推送 `.bin` 固件并自动重启生效
- `q`：退出
