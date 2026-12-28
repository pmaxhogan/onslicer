#!/bin/sh
# Stands in for a slicer in a test of slicers.rs: writes beside the project how it was started.
printf '%s\n' "$#" "$1" "$(pwd -P)" > started.tmp && mv started.tmp started
