# Funciones con parámetros y valor de retorno
from machine import Pin
import time

led = Pin("RB0", Pin.OUT)


def parpadeo(veces):
    for i in range(veces):
        led.on()
        time.sleep_ms(200)
        led.off()
        time.sleep_ms(200)


def doble(n):
    return n * 2


parpadeo(3)
time.sleep(1)
parpadeo(doble(2))
