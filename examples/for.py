# Parpadea RD0 cinco veces y se queda encendido
from machine import Pin
import time

led = Pin("RD0", Pin.OUT)

for i in range(5):
    led.on()
    time.sleep_ms(200)
    led.off()
    time.sleep_ms(200)

led.on()
