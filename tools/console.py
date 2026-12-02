"""Send lines to a board's serial console and print what comes back, without resetting it
(opening the port normally toggles DTR/RTS, which resets the ESP32).

usage: python3 tools/console.py /dev/serial/by-id/usb-1a86_… SECONDS ["command" ...]
e.g.:  python3 -u tools/console.py /dev/serial/by-id/…8643-if00 120 "raw 868.455 fsk 100" > captures/buva/x.log
Needs pyserial.
"""
import sys, time, serial
port, seconds, *lines = sys.argv[1:]
s = serial.Serial()
s.port = port; s.baudrate = 115200; s.timeout = 0.1
s.dtr = False; s.rts = False  # don't trigger the auto-reset circuit
s.open()
time.sleep(0.3); s.reset_input_buffer()
for line in lines:
    s.write(line.encode() + b"\r"); time.sleep(0.2)
end = time.time() + float(seconds)
while time.time() < end:
    sys.stdout.write(s.read(4096).decode(errors="replace").replace("\r", ""))
