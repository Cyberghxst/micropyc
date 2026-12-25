# Blink on RB0, MicroPython style (compiles to .hex; it does not
# run on the PIC as Python)
from machine import Pin
import time

led = Pin("RB0", Pin.OUT)

while True:
    led.on()
    time.sleep(0.5)
    led.off()
    time.sleep(0.5)
