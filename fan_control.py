import asyncio
import os
import socket
import struct
import sys
from bleak import BleakClient, BleakScanner

DEVICE_NAME = "ESP32C3-Fan"
UUID_DUTY = "12345678-1234-5678-1234-56789abcdef1"
UUID_OTA_EN = "12345678-1234-5678-1234-56789abcdef2"
UUID_WIFI_MODE = "12345678-1234-5678-1234-56789abcdef3"
UUID_WIFI_SSID = "12345678-1234-5678-1234-56789abcdef4"
UUID_WIFI_PASS = "12345678-1234-5678-1234-56789abcdef5"
UUID_WIFI_SAVE = "12345678-1234-5678-1234-56789abcdef6"
UUID_OTA_STATUS = "12345678-1234-5678-1234-56789abcdef7"


def cobs_encode(data: bytes) -> bytes:
    out = bytearray([0])
    code_idx = 0
    code = 1
    for b in data:
        if b == 0:
            out[code_idx] = code
            code_idx = len(out)
            out.append(0)
            code = 1
        else:
            out.append(b)
            code += 1
            if code == 0xFF:
                out[code_idx] = code
                code_idx = len(out)
                out.append(0)
                code = 1
    out[code_idx] = code
    out.append(0)
    return bytes(out)


def cobs_decode(data: bytes) -> bytes:
    out = bytearray()
    i = 0
    while i < len(data):
        code = data[i]
        i += 1
        for _ in range(1, code):
            out.append(data[i])
            i += 1
        if code < 0xFF and i < len(data):
            out.append(0)
    return bytes(out)


def tcp_ota_push(ip: str, bin_path: str):
    if not os.path.exists(bin_path):
        print(f"File not found: {bin_path}")
        return
    with open(bin_path, "rb") as f:
        fw = f.read()
    total = len(fw)
    print(f"Connecting to {ip}:9000, firmware size={total} bytes...")

    def send_recv(sock: socket.socket, payload: bytes) -> bytes:
        sock.sendall(cobs_encode(payload))
        buf = bytearray()
        while True:
            b = sock.recv(1)
            if not b:
                raise ConnectionError("TCP closed")
            if b[0] == 0:
                return cobs_decode(bytes(buf))
            buf.append(b[0])

    with socket.create_connection((ip, 9000), timeout=15) as sock:
        r = send_recv(sock, b"\x01" + struct.pack("<I", total))
        if len(r) < 2 or r[1] != 1:
            print("OTA Begin rejected")
            return
        offset = 0
        chunk_size = 256
        while offset < total:
            chunk = fw[offset : offset + chunk_size]
            r = send_recv(sock, b"\x02" + struct.pack("<I", offset) + chunk)
            if len(r) < 2 or r[1] != 1:
                print(f"OTA Chunk failed at {offset}")
                return
            offset += len(chunk)
            if offset % (chunk_size * 32) == 0 or offset == total:
                print(f"Progress: {offset}/{total} ({offset * 100 // total}%)")
        r = send_recv(sock, b"\x03")
        if len(r) < 2 or r[1] != 1:
            print("OTA End failed")
            return
        r = send_recv(sock, b"\x04")
        print("OTA Apply:", "OK (rebooting)" if len(r) >= 2 and r[1] == 1 else "FAILED")


async def main():
    print(f"Scanning for BLE device '{DEVICE_NAME}'...")
    device = await BleakScanner.find_device_by_name(DEVICE_NAME, timeout=10.0)
    if device is None:
        print(f"Device '{DEVICE_NAME}' not found.")
        sys.exit(1)

    print(f"Found {device.name} ({device.address}), connecting...")
    async with BleakClient(device) as client:
        print("Connected!")
        val = await client.read_gatt_char(UUID_DUTY)
        print(f"Current fan duty: {val[0]}%")
        print("Commands: <0-100> | ota on/off | mode sta/ap | wifi <ssid> <pass> [save] | status | push <ip> <bin> | q")

        while True:
            try:
                user_input = await asyncio.to_thread(input, "> ")
            except (EOFError, KeyboardInterrupt):
                break

            cmd = user_input.strip()
            if not cmd:
                continue
            parts = cmd.split()
            if parts[0].lower() in ("q", "quit", "exit"):
                break
            elif parts[0].isdigit():
                duty = max(0, min(100, int(parts[0])))
                await client.write_gatt_char(UUID_DUTY, bytes([duty]), response=True)
                print(f"Fan duty -> {duty}%")
            elif parts[0].lower() == "ota" and len(parts) >= 2:
                en = 1 if parts[1].lower() in ("on", "1", "true") else 0
                await client.write_gatt_char(UUID_OTA_EN, bytes([en]), response=True)
                print(f"OTA -> {'ON' if en else 'OFF'}")
            elif parts[0].lower() == "mode" and len(parts) >= 2:
                m = 1 if parts[1].lower() == "ap" else 0
                await client.write_gatt_char(UUID_WIFI_MODE, bytes([m]), response=True)
                print(f"Wi-Fi mode -> {'AP' if m else 'STA'}")
            elif parts[0].lower() == "wifi" and len(parts) >= 3:
                ssid_b = parts[1].encode("utf-8")[:32].ljust(32, b"\x00")
                pass_b = parts[2].encode("utf-8")[:64].ljust(64, b"\x00")
                save = 1 if (len(parts) >= 4 and parts[3].lower() == "save") else 0
                await client.write_gatt_char(UUID_WIFI_SSID, ssid_b, response=True)
                await client.write_gatt_char(UUID_WIFI_PASS, pass_b, response=True)
                await client.write_gatt_char(UUID_WIFI_SAVE, bytes([save]), response=True)
                print(f"Wi-Fi configured (save_nvs={bool(save)})")
            elif parts[0].lower() == "status":
                st = await client.read_gatt_char(UUID_OTA_STATUS)
                en, mode, conn = st[0], st[1], st[2]
                ip = f"{st[3]}.{st[4]}.{st[5]}.{st[6]}"
                print(f"OTA={'ON' if en else 'OFF'} Mode={'AP' if mode else 'STA'} Connected={bool(conn)} IP={ip}")
            elif parts[0].lower() == "push" and len(parts) >= 3:
                await asyncio.to_thread(tcp_ota_push, parts[1], parts[2])
            else:
                print("Unknown command.")


if __name__ == "__main__":
    asyncio.run(main())
