# utilities.py - a local library for the example.
#
# It lives next to main.py: `import utilities` finds it with no
# paths. The WAIT constant is substituted at compile time, the
# `count` variable is a global owned by the module (from main it
# is read as utilities.count), and functions nobody calls take up
# no flash.

from machine import Pin
import time

WAIT = 150

led = Pin("RD0", Pin.OUT)
count = 0


def pulse():
    count += 1
    led.on()
    time.sleep_ms(WAIT)
    led.off()
    time.sleep_ms(WAIT)
    return count


def never_used():
    # This function is not included in the .hex.
    led.on()
    time.sleep(5)
    led.off()
