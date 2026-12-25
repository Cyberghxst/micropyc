# examples/u16.py - 16-bit integers (u16, 0..65535)
#
# A literal greater than 255 declares a u16 variable, and
# sensor.read_u16() returns the full ADC reading (10 bits,
# 0..1023) instead of the 8 bits of .read().
#
# A potentiometer on RA0: the LED on RB0 turns on when the
# reading passes halfway (512). The u16 counter counts samples
# and every 1000 toggles the LED on RB1 as a heartbeat: counting
# to 1000 does not fit in a u8.
from machine import ADC, Pin
import time

sensor = ADC(Pin("RA0"))
led = Pin("RB0", Pin.OUT)
heartbeat = Pin("RB1", Pin.OUT)

counter = u16(0)

while True:
    value = sensor.read_u16()  # 0..1023, a u16 variable
    if value > 512:
        led.on()
    else:
        led.off()

    counter += 1
    if counter >= 1000:
        counter = 0
        heartbeat.toggle()

    time.sleep_ms(10)
