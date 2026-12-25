# Functions with parameters and a return value
from machine import Pin
import time

led = Pin("RB0", Pin.OUT)


def blink(times):
    for i in range(times):
        led.on()
        time.sleep_ms(200)
        led.off()
        time.sleep_ms(200)


def double(n):
    return n * 2


blink(3)
time.sleep(1)
blink(double(2))
