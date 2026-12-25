# Count from 0 to 10, then turn RB1 on
from machine import Pin
import time

led = Pin("RB1", Pin.OUT)
x = 0

while x < 10:
    x += 1
    time.sleep_ms(200)

led.on()
