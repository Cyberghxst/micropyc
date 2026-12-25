# utilidades.py - una librería local del ejemplo.
#
# Vive junto a main.py: `import utilidades` la encuentra sin
# rutas. La constante ESPERA se sustituye al compilar, la
# variable `cuenta` es una global propia del módulo (desde main
# se lee como utilidades.cuenta) y las funciones que nadie
# llama no ocupan flash.

from machine import Pin
import time

ESPERA = 150

led = Pin("RD0", Pin.OUT)
cuenta = 0


def pulso():
    cuenta += 1
    led.on()
    time.sleep_ms(ESPERA)
    led.off()
    time.sleep_ms(ESPERA)
    return cuenta


def nunca_se_usa():
    # Esta función no se incluye en el .hex.
    led.on()
    time.sleep(5)
    led.off()
