# Button on RB1 turns on the LED on RB0
# (RB1 needs a pull-down resistor: it reads 1 when pressed)
from machine import Pin
import time

led = Pin("RB0", Pin.OUT)
button = Pin("RB1", Pin.IN)

while True:
    if button.value():
        led.on()
    else:
        led.off()
    time.sleep_ms(20)
