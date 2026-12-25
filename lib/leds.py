# leds.py - librería estándar de micropyc.
#
# Dos LEDs de ejemplo en RB0 (rojo) y RB1 (verde). Al importar
# este módulo, los pines se configuran solos; las funciones que
# no uses no ocupan flash (el compilador solo incluye el código
# alcanzable).
#
# Uso:
#   import leds
#   leds.parpadear(5)
#
#   from leds import alternar
#   alternar(10)

from machine import Pin
import time

# Constante de módulo: se sustituye en tiempo de compilación.
ESPERA_MS = 200

led_rojo = Pin("RB0", Pin.OUT)
led_verde = Pin("RB1", Pin.OUT)


def apagar_todo():
    led_rojo.off()
    led_verde.off()


def parpadear(veces):
    for i in range(veces):
        led_rojo.on()
        time.sleep_ms(ESPERA_MS)
        led_rojo.off()
        time.sleep_ms(ESPERA_MS)


def alternar(veces):
    for i in range(veces):
        led_rojo.on()
        led_verde.off()
        time.sleep_ms(ESPERA_MS)
        led_rojo.off()
        led_verde.on()
        time.sleep_ms(ESPERA_MS)
    apagar_todo()
