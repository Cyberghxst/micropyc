# Two LEDs alternating: RB0 and RB1 take turns every 300 ms
from machine import Pin
import time

led0 = Pin("RB0", Pin.OUT)
led1 = Pin("RB1", Pin.OUT)
i = 0

while True:
    if i == 0:
        led0.on()
        led1.off()
        i = 1
    else:
        led0.off()
        led1.on()
        i = 0
    time.sleep_ms(300)
