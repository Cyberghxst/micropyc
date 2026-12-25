# UART and print: serial console on RC6 (TX) / RC7 (RX).
#
# Wiring: a USB-to-serial adapter at TTL levels (5 V) -- adapter
# RX to RC6, adapter TX to RC7, grounds together. Never connect
# a real RS232 port directly: its voltages would damage the PIC.
# Open the adapter at 9600 baud, 8 data bits, no parity, 1 stop
# bit, and type a command followed by Enter:
#
#     on      turns the LED on RB0 on
#     off     turns it off
#
# Characters are echoed as they arrive and collected into a
# fixed-size list (there is no readline(): a received line has
# no compile-time length). Once a second the potentiometer on
# RA0 is printed as a decimal value. Type at human speed:
# pasting a long text can overrun the 2-byte receive buffer.
from machine import ADC, Pin, UART
import time

uart = UART(1, baudrate=9600)
led = Pin("RB0", Pin.OUT)
sensor = ADC(Pin("RA0"))

command = [0, 0, 0, 0]  # up to 4 received character codes
length = 0
ticks = u16(0)

print("micropyc UART example")
print("type 'on' or 'off' and press Enter")

while True:
    if uart.any():
        code = uart.readchar()
        if code == ord("\n") or code == ord("\r"):
            print()
            if length == 2 and command[0] == ord("o") and command[1] == ord("n"):
                led.on()
                print("LED on")
            elif length == 3 and command[0] == ord("o") and command[1] == ord("f") and command[2] == ord("f"):
                led.off()
                print("LED off")
            elif length > 0:
                print("unknown command: type on or off")
            length = 0
        elif length < 4:
            command[length] = code
            length += 1
            uart.writechar(code)  # echo

    ticks += 1
    if ticks >= 1000:
        ticks = 0
        value = sensor.read_u16()  # 0..1023
        print("value:", value)

    time.sleep_ms(1)
