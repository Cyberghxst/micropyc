# Cuenta de 0 a 10 y enciende RB1
from machine import Pin
import time

led = Pin("RB1", Pin.OUT)
x = 0

while x < 10:
    x += 1
    time.sleep_ms(200)

led.on()
