"""Reset the ESP32 via RTS (EN) and print its boot output for N seconds. usage: bootlog.py PORT SECONDS"""
import sys, time, serial
port, seconds = sys.argv[1], float(sys.argv[2])
s = serial.Serial()
s.port = port; s.baudrate = 115200; s.timeout = 0.1
s.dtr = False; s.rts = False
s.open()
s.rts = True; time.sleep(0.1); s.rts = False  # EN low, then high: run (DTR high keeps IO0 up)
end = time.time() + seconds
while time.time() < end:
    sys.stdout.write(s.read(4096).decode(errors="replace").replace("\r", ""))
    sys.stdout.flush()
