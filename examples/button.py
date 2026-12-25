# Botón en RB1 enciende el LED de RB0
# (RB1 necesita resistencia pull-down: lee 1 al presionar)
from machine import Pin
import time

led = Pin("RB0", Pin.OUT)
boton = Pin("RB1", Pin.IN)

while True:
    if boton.value():
        led.on()
    else:
        led.off()
    time.sleep_ms(20)
