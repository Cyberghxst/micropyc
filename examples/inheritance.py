# inheritance.py - single inheritance with static instances.
#
# Device holds the pin and state every output shares. Led and
# Buzzer inherit those fields and methods, add their own field,
# and override alarm()/toggle(). A base method calling
# self.alarm() dispatches to the subclass override, and
# super() calls the base version.

from machine import Pin
import time


class Device:
    def __init__(self, pin):
        self.pin = pin
        self.state = 0
        self.changes = 0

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
        self.changes += 1

    def alarm(self):
        self.turn_on()
        time.sleep_ms(100)
        self.turn_off()

    def announce(self):
        # Dispatches to the subclass alarm() for each instance.
        self.alarm()


class Led(Device):
    def __init__(self, output, brightness):
        super().__init__(output)
        self.brightness = brightness

    def alarm(self):
        # Blink twice instead of one long pulse.
        self.toggle()
        time.sleep_ms(50)
        self.toggle()


class Buzzer(Device):
    def __init__(self, output, volume):
        super().__init__(output)
        self.volume = volume

    def toggle(self):
        super().toggle()
        self.changes += 10


red = Led(Pin("RB0", Pin.OUT), 3)
buzzer = Buzzer(Pin("RB1", Pin.OUT), 5)

while True:
    red.announce()
    buzzer.toggle()
    if isinstance(red, Device):
        red.toggle()
    if red.changes >= 10:
        buzzer.announce()
        red.changes = 0
    time.sleep_ms(250)
