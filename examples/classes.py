# classes.py - classes with static instances.
#
# Each instance reserves its fields in RAM and its methods compile
# as their own functions. The `pin` field holds a real Pin object:
# self.pin.on() works.

from machine import Pin
import time


class Led:
    def __init__(self, pin):
        self.pin = pin
        self.state = 0
        self.count = 0

    def turn_on(self):
        self.pin.on()
        self.state = 1

    def turn_off(self):
        self.pin.off()
        self.state = 0

    def toggle(self):
        if self.state:
            self.turn_off()
        else:
            self.turn_on()
        self.count += 1


class Counter:
    def __init__(self, limit):
        self.limit = limit
        self.value = 0

    def advance(self):
        self.value += 1
        if self.value >= self.limit:
            self.value = 0
            return 1
        return 0


red = Led(Pin("RB0", Pin.OUT))
green = Led(Pin("RB1", Pin.OUT))
counter = Counter(10)

while True:
    red.toggle()
    if counter.advance():
        green.toggle()
    time.sleep_ms(250)
