# A 4-LED sequence (RB0..RB3) from a list of patterns: each
# number says which LED lights up (1, 2, 4 or 8) and the list is
# walked in order, back and forth. The list has a fixed size:
# there is no append(), but an element can be changed by index.
from machine import Pin
import time

led1 = Pin("RB0", Pin.OUT)
led2 = Pin("RB1", Pin.OUT)
led3 = Pin("RB2", Pin.OUT)
led4 = Pin("RB3", Pin.OUT)

patterns = [1, 2, 4, 8, 4, 2]

while True:
    for i in range(len(patterns)):
        pattern = patterns[i]
        if pattern == 1:
            led1.on()
            led2.off()
            led3.off()
            led4.off()
        elif pattern == 2:
            led1.off()
            led2.on()
            led3.off()
            led4.off()
        elif pattern == 4:
            led1.off()
            led2.off()
            led3.on()
            led4.off()
        else:
            led1.off()
            led2.off()
            led3.off()
            led4.on()
        time.sleep_ms(200)
