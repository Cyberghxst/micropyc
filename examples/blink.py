# Parpadeo en RB0, estilo MicroPython (compila a .hex, no corre en el PIC)
from machine import Pin
import time

led = Pin("RB0", Pin.OUT)

while True:
    led.on()
    time.sleep(0.5)
    led.off()
    time.sleep(0.5)
