# leds.py - micropyc standard library.
#
# Two example LEDs on RB0 (red) and RB1 (green). Importing this
# module sets the pins up by itself; functions you do not use take
# up no flash (the compiler only includes reachable code).
#
# Usage:
#   import leds
#   leds.blink(5)
#
#   from leds import alternate
#   alternate(10)

from machine import Pin
import time

# Module constant: substituted at compile time.
WAIT_MS = 200

red_led = Pin("RB0", Pin.OUT)
green_led = Pin("RB1", Pin.OUT)


def all_off():
    red_led.off()
    green_led.off()


def blink(times):
    for i in range(times):
        red_led.on()
        time.sleep_ms(WAIT_MS)
        red_led.off()
        time.sleep_ms(WAIT_MS)


def alternate(times):
    for i in range(times):
        red_led.on()
        green_led.off()
        time.sleep_ms(WAIT_MS)
        red_led.off()
        green_led.on()
        time.sleep_ms(WAIT_MS)
    all_off()
