import asyncio
import sys
from bleak import BleakClient, BleakScanner

DEVICE_NAME = "ESP32C3-Fan"
CHAR_UUID = "12345678-1234-5678-1234-56789abcdef1"


async def main():
    print(f"Scanning for BLE device '{DEVICE_NAME}'...")
    device = await BleakScanner.find_device_by_name(DEVICE_NAME, timeout=10.0)
    if device is None:
        print(f"Device '{DEVICE_NAME}' not found. Make sure ESP32-C3 is powered on and advertising.")
        sys.exit(1)

    print(f"Found {device.name} ({device.address}), connecting...")
    async with BleakClient(device) as client:
        print("Connected!")
        val = await client.read_gatt_char(CHAR_UUID)
        print(f"Current fan duty: {val[0]}%")

        while True:
            try:
                user_input = await asyncio.to_thread(input, "Enter fan speed (0-100, or 'q' to quit): ")
            except (EOFError, KeyboardInterrupt):
                break

            cmd = user_input.strip().lower()
            if cmd in ("q", "quit", "exit"):
                break
            if not cmd:
                continue

            try:
                duty = int(cmd)
            except ValueError:
                print("Please enter an integer between 0 and 100.")
                continue

            duty = max(0, min(100, duty))
            await client.write_gatt_char(CHAR_UUID, bytes([duty]), response=True)
            readback = await client.read_gatt_char(CHAR_UUID)
            print(f"Fan duty set to {readback[0]}%")

    print("Disconnected.")


if __name__ == "__main__":
    asyncio.run(main())
