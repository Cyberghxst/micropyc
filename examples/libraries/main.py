# main.py - imports and libraries.
#
# Compile with:  micropyc examples/libraries/main.py
# (imports resolve from this file's folder and from the project's
# lib/; everything ends up in a single main.hex)

import utilities
from utilities import WAIT
import leds

# The standard library lib/leds.py sets up RB0/RB1 by itself.
leds.blink(3)

while True:
    utilities.pulse()
    if utilities.count >= 10:
        leds.alternate(2)
        utilities.count = 0
    # WAIT is the utilities constant, already substituted.
    leds.green_led.on()
    leds.green_led.off()
